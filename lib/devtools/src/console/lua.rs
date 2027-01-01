//! The Console's Luau REPL: one sandboxed VM per inspected document
//! (memory capped at [`MEMORY`], every evaluation interrupted after
//! [`BUDGET`]) with Chrome's console API over the inspected document.
//!
//! The document is reachable only while a request runs, without unsafe
//! code: each evaluation opens a [`Lua::scope`] whose scoped host function
//! borrows the agent's [`Cx`]; the `'static` API ([`El`], [`Doc`],
//! [`Sheet`], `print`, …) hands it a [`Job`] through [`Shared`] and calls
//! it ([`with_doc`]). Outside a request the host is gone and the API says
//! so.
//!
//! | name | does |
//! |---|---|
//! | `$0`…`$4` | the selected element and the ones before it |
//! | `$(sel)`, `$$(sel)` | the first / every element matching `sel` |
//! | `$_` | the last result |
//! | `document` | `query`, `query_all`, `body`, `root`, `focused`, `sheets()`, `sheet(name)` |
//! | `inspect(x)` | selects element `x` and reveals it in Elements |
//! | `copy(x)`, `clear()`, `state()`, `run(cmd)`, `help()` | clipboard, console, app state, scenario commands |

use std::{
	cell::{Cell, RefCell},
	fmt::Write as _,
	rc::Rc,
	time::{Duration, Instant},
};

use mlua::{
	AnyUserData, Error, Function, Lua, LuaSerdeExt, MetaMethod, MultiValue, ObjectLike, Table,
	UserData, UserDataFields, UserDataMethods, Value, VmState,
};
use stencil_i18n::tr;
use stencil_ui::{
	AttrValue, Document, NodeId, NodeKind, ScrollBlock,
	css::{self, Property},
};

use super::{Completion, Prop, Remote, ValueKind, syntax};
use crate::{agent::Cx, node};

/// How long one evaluation may run.
const BUDGET: Duration = if cfg!(test) {
	Duration::from_millis(150)
} else {
	Duration::from_secs(2)
};

/// The VM's memory.
const MEMORY: usize = 64 << 20;

/// Values kept for expansion; older handles expire.
const KEEP: u32 = 10_000;

/// Entries a table preview shows.
const PREVIEW: usize = 5;

/// Children an expanded value lists.
const PROPS: usize = 200;

/// Characters of a string inside a preview.
const SHORT: usize = 40;

/// Output byte cap for `copy` serializing a table.
const COPY_MAX_BYTES: usize = 1 << 20;

/// Maximum values visited while `copy` serializes a table.
const COPY_MAX_NODES: usize = 200_000;

/// What the API says outside a request.
const NO_DOCUMENT: &str = "console.no_document";

/// Luau's reserved words (completed too).
const KEYWORDS: &[&str] = &[
	"and", "break", "continue", "do", "else", "elseif", "end", "false", "for", "function", "if",
	"in", "local", "nil", "not", "or", "repeat", "return", "then", "true", "until", "while",
];

/// An element's fields.
const EL_FIELDS: &[&str] = &["children", "classes", "id", "parent", "tag", "text"];

/// An element's methods.
const EL_METHODS: &[&str] = &[
	"add_class",
	"attr",
	"click",
	"closest",
	"focus",
	"has_class",
	"listeners",
	"matches",
	"rect",
	"remove",
	"remove_attr",
	"remove_class",
	"scroll_into_view",
	"set_attr",
	"set_style",
	"style",
	"toggle_class",
];

/// `document`'s fields.
const DOC_FIELDS: &[&str] = &["body", "focused", "root"];

/// `document`'s methods.
const DOC_METHODS: &[&str] = &["query", "query_all", "sheet", "sheets"];

/// A sheet's fields.
const SHEET_FIELDS: &[&str] = &["name", "rules", "user_agent"];

/// A sheet's methods.
const SHEET_METHODS: &[&str] = &["replace", "source"];

/// Something an evaluation logs.
pub(super) enum Out {
	/// `print`'s arguments.
	Print(Vec<Remote>),
	/// What the code returned.
	Result(Vec<Remote>),
	/// It failed.
	Error {
		/// The message.
		message: String,
		/// The stack, innermost first.
		trace:   Vec<String>,
	},
	/// `clear()`.
	Clear,
	/// `inspect()` of an element.
	Reveal(NodeId),
}

/// Work on the document an API function hands the scoped host.
type Job = Box<dyn FnOnce(&Lua, &mut Cx<'_>) -> mlua::Result<()>>;

/// State the API reaches through the VM's app data.
struct Shared {
	/// The current request's host function (`None` between requests).
	host:     RefCell<Option<Function>>,
	/// The job the host runs next.
	job:      RefCell<Option<Job>>,
	/// What the request logged so far.
	out:      RefCell<Vec<Out>>,
	/// When the running evaluation times out.
	deadline: Cell<Option<Instant>>,
	/// Values kept for expansion, by handle.
	objects:  Table,
	/// The newest handle.
	next:     Cell<u32>,
}

/// The REPL of one inspected document.
pub(super) struct Repl {
	/// The VM.
	lua:    Lua,
	/// What the API shares with it.
	shared: Rc<Shared>,
	/// `$temp` variables stored so far.
	temps:  u32,
}

impl Repl {
	/// A sandboxed VM with the console API.
	pub(super) fn new() -> mlua::Result<Self> {
		let lua = Lua::new();
		lua.set_memory_limit(MEMORY)?;
		let shared = Rc::new(Shared {
			host:     RefCell::new(None),
			job:      RefCell::new(None),
			out:      RefCell::new(Vec::new()),
			deadline: Cell::new(None),
			objects:  lua.create_table()?,
			next:     Cell::new(0),
		});
		lua.set_app_data(Rc::clone(&shared));
		let timer = Rc::clone(&shared);
		lua.set_interrupt(move |_| match timer.deadline.get() {
			Some(at) if Instant::now() >= at => {
				Err(fail(tr!("console.timeout", seconds = BUDGET.as_secs_f32())))
			},
			_ => Ok(VmState::Continue),
		});
		install(&lua)?;
		lua.sandbox(true)?;
		Ok(Self { lua, shared, temps: 0 })
	}

	/// Runs `code` (an expression, else statements) and returns what it
	/// logged and returned.
	pub(super) fn eval(&self, cx: &mut Cx<'_>, code: &str) -> Vec<Out> {
		let src = syntax::rewrite(code);
		let compile = |src: &str| self.lua.load(src).set_name("=console").into_function();
		let func = match compile(&format!("return {src}")).or_else(|_| compile(&src)) {
			Ok(func) => func,
			Err(e) => return vec![error_out(&e)],
		};
		if let Err(e) = self.set_history(cx) {
			return vec![error_out(&e)];
		}
		let shared = &*self.shared;
		let globals = self.lua.globals();
		let result: mlua::Result<Vec<Remote>> = within(&self.lua, shared, cx, |cell| {
			shared.deadline.set(Some(Instant::now() + BUDGET));
			let values = func.call::<MultiValue>(());
			shared.deadline.set(None);
			let values = values?;
			if let Some(first) = values.front() {
				globals.raw_set(format!("{}_", syntax::DOLLAR), first.clone())?;
			}
			let mut cx = cell.borrow_mut();
			let doc = cx.doc();
			values
				.iter()
				.map(|v| remote(shared, doc, v, false))
				.collect()
		});
		let mut outs = std::mem::take(&mut *shared.out.borrow_mut());
		match result {
			Ok(values) if values.is_empty() => {},
			Ok(values) => outs.push(Out::Result(values)),
			Err(e) => outs.push(error_out(&e)),
		}
		outs
	}

	/// Stores element `node` as the next `$tempN`; returns the name and the
	/// element's value.
	pub(super) fn store(
		&mut self,
		cx: &mut Cx<'_>,
		node: NodeId,
	) -> Result<(String, Remote), String> {
		self.temps += 1;
		let name = format!("temp{}", self.temps);
		let value = Value::UserData(
			self
				.lua
				.create_userdata(El(node))
				.map_err(|e| e.to_string())?,
		);
		self
			.lua
			.globals()
			.raw_set(format!("{}{name}", syntax::DOLLAR), value.clone())
			.map_err(|e| e.to_string())?;
		let remote = remote(&self.shared, cx.doc(), &value, false).map_err(|e| e.to_string())?;
		Ok((format!("${name}"), remote))
	}

	/// What may replace the word at the end of `input`.
	pub(super) fn complete(&self, cx: &mut Cx<'_>, input: &str) -> Completion {
		let mut completion =
			Completion { input: input.to_owned(), start: input.len(), items: Vec::new() };
		let Some(word) = syntax::word_at_end(input) else {
			return completion;
		};
		completion.start = word.start;
		if self.set_history(cx).is_err() {
			return completion;
		}
		let lua = &self.lua;
		let names: mlua::Result<Vec<String>> = within(lua, &self.shared, cx, |_| match word.base {
			None => Ok(global_names(lua)),
			Some((base, sep)) => Ok(member_names(lua, &resolve(lua, base)?, sep)),
		});
		let mut items: Vec<String> = names
			.unwrap_or_default()
			.into_iter()
			.map(|n| syntax::restore(&n))
			.filter(|n| {
				n.starts_with(word.partial) && (!n.starts_with("__") || word.partial.starts_with("__"))
			})
			.collect();
		items.sort();
		items.dedup();
		completion.items = items;
		completion
	}

	/// The children of the value with handle `id`.
	pub(super) fn expand(&self, cx: &mut Cx<'_>, id: u32) -> Vec<Prop> {
		let shared = &*self.shared;
		let value = shared.objects.raw_get::<Value>(id).unwrap_or(Value::Nil);
		let overlay = cx.core.overlay.root();
		let doc = cx.target.document();
		let mut props = Vec::new();
		let mut push = |key: String, value: &Value| {
			if let Ok(value) = remote(shared, doc, value, false) {
				props.push(Prop { key, value });
			}
		};
		match &value {
			Value::Table(table) => {
				let entries = sorted_pairs(table);
				for (key, value) in entries.iter().take(PROPS) {
					push(key_text(key), value);
				}
				if entries.len() > PROPS {
					let more = tr!("console.more_properties", count = entries.len() - PROPS);
					props.push(Prop { key: "…".to_owned(), value: plain(ValueKind::Other, &more) });
				}
			},
			Value::UserData(ud) => {
				let kids = if let Ok(el) = ud.borrow::<El>() {
					element_children(doc, el.0, overlay)
				} else if ud.borrow::<Doc>().is_ok() {
					vec![doc.root()]
				} else {
					Vec::new()
				};
				for (i, kid) in kids.into_iter().take(PROPS).enumerate() {
					if let Ok(ud) = self.lua.create_userdata(El(kid)) {
						push((i + 1).to_string(), &Value::UserData(ud));
					}
				}
			},
			_ => {},
		}
		props
	}

	/// The oldest handle still kept.
	pub(super) fn oldest(&self) -> u32 {
		self.shared.next.get().saturating_sub(KEEP) + 1
	}

	/// Drops every kept value (the console was cleared).
	pub(super) fn forget(&self) {
		let _ = self.shared.objects.clear();
	}

	/// Points `$0`…`$4` at the selection history.
	fn set_history(&self, cx: &mut Cx<'_>) -> mlua::Result<()> {
		let globals = self.lua.globals();
		let history = cx.core.history.clone();
		let doc = cx.doc();
		for i in 0..5 {
			let value = match history.get(i).filter(|n| doc.contains(**n)) {
				Some(node) => Value::UserData(self.lua.create_userdata(El(*node))?),
				None => Value::Nil,
			};
			globals.raw_set(format!("{}{i}", syntax::DOLLAR), value)?;
		}
		Ok(())
	}
}

/// Runs `body` with the document reachable from the API.
fn within<'c, 'x, R>(
	lua: &Lua,
	shared: &Shared,
	cx: &'c mut Cx<'x>,
	body: impl FnOnce(&RefCell<&'c mut Cx<'x>>) -> mlua::Result<R>,
) -> mlua::Result<R> {
	let cell = RefCell::new(cx);
	lua.scope(|scope| {
		let host = scope.create_function(|lua, ()| {
			let job = shared
				.job
				.borrow_mut()
				.take()
				.ok_or_else(|| fail(tr!("console.no_pending_request")))?;
			let mut cx = cell
				.try_borrow_mut()
				.map_err(|_| fail(tr!("console.document_busy")))?;
			job(lua, &mut cx)
		})?;
		shared.host.replace(Some(host));
		let result = body(&cell);
		shared.host.replace(None);
		result
	})
}

/// Runs `f` on the document through the current request's host.
fn with_doc<R: 'static>(
	lua: &Lua,
	f: impl FnOnce(&Lua, &mut Cx<'_>) -> mlua::Result<R> + 'static,
) -> mlua::Result<R> {
	let shared = shared(lua)?;
	let host = shared
		.host
		.borrow()
		.clone()
		.ok_or_else(|| fail(tr!(NO_DOCUMENT)))?;
	let slot: Rc<RefCell<Option<R>>> = Rc::new(RefCell::new(None));
	let out = Rc::clone(&slot);
	shared.job.replace(Some(Box::new(move |lua, cx| {
		*out.borrow_mut() = Some(f(lua, cx)?);
		Ok(())
	})));
	host.call::<()>(())?;
	let result = slot.borrow_mut().take();
	result.ok_or_else(|| fail(tr!(NO_DOCUMENT)))
}

/// [`with_doc`] for element `node`, failing once it is removed.
fn on_el<R: 'static>(
	lua: &Lua,
	node: NodeId,
	f: impl FnOnce(&Lua, &mut Cx<'_>, NodeId) -> mlua::Result<R> + 'static,
) -> mlua::Result<R> {
	with_doc(lua, move |lua, cx| {
		if !cx.doc().contains(node) {
			return Err(fail(tr!("console.element_removed")));
		}
		f(lua, cx, node)
	})
}

/// The VM's [`Shared`].
fn shared(lua: &Lua) -> mlua::Result<Rc<Shared>> {
	lua.app_data_ref::<Rc<Shared>>()
		.map(|s| Rc::clone(&s))
		.ok_or_else(|| fail(tr!(NO_DOCUMENT)))
}

/// A runtime error.
fn fail(message: impl Into<String>) -> Error {
	Error::RuntimeError(message.into())
}

/// Installs the API as (read-only, once sandboxed) globals.
fn install(lua: &Lua) -> mlua::Result<()> {
	let g = lua.globals();
	let d = syntax::DOLLAR;
	g.set("document", Doc)?;
	g.set(d, lua.create_function(|lua, sel: String| with_doc(lua, move |_, cx| query(cx, &sel)))?)?;
	g.set(
		format!("{d}{d}"),
		lua.create_function(|lua, sel: String| with_doc(lua, move |_, cx| query_all(cx, &sel)))?,
	)?;
	g.set(
		"print",
		lua.create_function(|lua, args: MultiValue| {
			let args: Vec<Value> = args.into_iter().collect();
			with_doc(lua, move |lua, cx| {
				let shared = shared(lua)?;
				let doc = cx.doc();
				let values = args
					.iter()
					.map(|v| remote(&shared, doc, v, true))
					.collect::<mlua::Result<_>>()?;
				shared.out.borrow_mut().push(Out::Print(values));
				Ok(())
			})
		})?,
	)?;
	g.set(
		"inspect",
		lua.create_function(|lua, value: Value| {
			if let Value::UserData(ud) = &value
				&& let Ok(el) = ud.borrow::<El>()
			{
				let node = el.0;
				on_el(lua, node, |lua, cx, node| {
					cx.select(Some(node));
					shared(lua)?.out.borrow_mut().push(Out::Reveal(node));
					Ok(())
				})?;
			}
			Ok(value)
		})?,
	)?;
	g.set(
		"copy",
		lua.create_function(|lua, value: Value| {
			let deadline = shared(lua)?.deadline.get();
			with_doc(lua, move |_, cx| {
				let text = match &value {
					Value::String(s) => s.to_string_lossy(),
					Value::UserData(ud) if ud.borrow::<El>().is_ok() => {
						let node = ud.borrow::<El>()?.0;
						outer_html(cx.doc(), node)
					},
					other => {
						let doc = cx.doc();
						let mut state = Deep::new(deadline);
						deep(doc, other, 0, &mut state)?;
						state.out
					},
				};
				cx.target.copy(&text);
				Ok(())
			})
		})?,
	)?;
	g.set(
		"clear",
		lua.create_function(|lua, ()| {
			shared(lua)?.out.borrow_mut().push(Out::Clear);
			Ok(())
		})?,
	)?;
	g.set(
		"state",
		lua.create_function(|lua, ()| {
			let json = with_doc(lua, |_, cx| Ok(cx.target.state()))?;
			lua.to_value(&json)
		})?,
	)?;
	g.set(
		"run",
		lua.create_function(|lua, command: String| {
			let json = with_doc(lua, move |_, cx| cx.target.run(&command).map_err(fail))?;
			lua.to_value(&json)
		})?,
	)?;
	g.set(
		"help",
		lua.create_function(|lua, ()| {
			shared(lua)?.out.borrow_mut().push(Out::Print(vec![plain(
				ValueKind::Text,
				&tr!("console.help", sheet_fields = "{name, rules, user_agent}"),
			)]));
			Ok(())
		})?,
	)?;
	Ok(())
}

/// The first element outside the overlay matching `sel`.
fn query(cx: &mut Cx<'_>, sel: &str) -> mlua::Result<Option<El>> {
	Ok(query_all(cx, sel)?.into_iter().next())
}

/// Every element outside the overlay matching `sel`, in document order.
fn query_all(cx: &mut Cx<'_>, sel: &str) -> mlua::Result<Vec<El>> {
	let overlay = cx.core.overlay.root();
	let doc = cx.target.document();
	let found = doc.query_all(sel).map_err(|e| {
		fail(tr!("console.invalid_selector", selector = format!("{sel:?}"), error = e.message))
	})?;
	Ok(found
		.into_iter()
		.filter(|n| !inside(doc, *n, overlay))
		.map(El)
		.collect())
}

/// Whether `node` is in the subtree of `root`.
fn inside(doc: &Document, node: NodeId, root: Option<NodeId>) -> bool {
	let Some(root) = root else { return false };
	let mut at = Some(node);
	while let Some(n) = at {
		if n == root {
			return true;
		}
		at = doc.parent(n);
	}
	false
}

/// `node`'s element children outside the overlay.
fn element_children(doc: &Document, node: NodeId, overlay: Option<NodeId>) -> Vec<NodeId> {
	doc.children(node)
		.iter()
		.copied()
		.filter(|&c| {
			let n = doc.node(c);
			matches!(n.kind, NodeKind::Element(_)) && n.pseudo.is_none() && Some(c) != overlay
		})
		.collect()
}

/// Checks that `sel` parses.
fn selector(sel: &str) -> mlua::Result<()> {
	css::parse_selectors(sel).map(|_| ()).map_err(|e| {
		fail(tr!("console.invalid_selector", selector = format!("{sel:?}"), error = e.message))
	})
}

/// An element of the inspected document.
#[derive(Clone, Copy, Debug)]
struct El(NodeId);

impl UserData for El {
	fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
		fields.add_meta_field(MetaMethod::Type, "element");
		fields.add_field_method_get("tag", |lua, this| {
			on_el(lua, this.0, |_, cx, n| {
				Ok(match &cx.doc().node(n).kind {
					NodeKind::Element(tag) => tag.name().to_owned(),
					NodeKind::Text(_) => "#text".to_owned(),
				})
			})
		});
		fields.add_field_method_get("id", |lua, this| {
			on_el(lua, this.0, |_, cx, n| {
				Ok(cx
					.doc()
					.attr(n, "id")
					.and_then(|v| v.text())
					.map(|v| v.into_owned()))
			})
		});
		fields.add_field_method_get("classes", |lua, this| {
			on_el(lua, this.0, |_, cx, n| {
				Ok(cx
					.doc()
					.node(n)
					.classes
					.iter()
					.map(|c| c.text().to_string())
					.collect::<Vec<_>>())
			})
		});
		fields.add_field_method_get("text", |lua, this| {
			on_el(lua, this.0, |_, cx, n| Ok(cx.doc().text_content(n)))
		});
		fields.add_field_method_set("text", |lua, this, text: String| {
			on_el(lua, this.0, move |_, cx, n| {
				cx.doc().set_text(n, &text);
				Ok(())
			})
		});
		fields.add_field_method_get("parent", |lua, this| {
			on_el(lua, this.0, |_, cx, n| {
				let doc = cx.doc();
				Ok(doc
					.parent(n)
					.filter(|p| matches!(doc.node(*p).kind, NodeKind::Element(_)))
					.map(El))
			})
		});
		fields.add_field_method_get("children", |lua, this| {
			on_el(lua, this.0, |_, cx, n| {
				let overlay = cx.core.overlay.root();
				Ok(element_children(cx.doc(), n, overlay)
					.into_iter()
					.map(El)
					.collect::<Vec<_>>())
			})
		});
	}

	fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
		methods.add_meta_method(MetaMethod::ToString, |lua, this, ()| {
			on_el(lua, this.0, |_, cx, n| Ok(format!("<{}>", node::describe(cx.doc(), n))))
		});
		methods.add_meta_method(MetaMethod::Eq, |_, this, other: AnyUserData| {
			Ok(other.borrow::<Self>().is_ok_and(|o| o.0 == this.0))
		});
		methods.add_method("attr", |lua, this, name: String| {
			on_el(lua, this.0, move |_, cx, n| {
				Ok(cx
					.doc()
					.attr(n, &name)
					.and_then(|v| v.text())
					.map(|v| v.into_owned()))
			})
		});
		methods.add_method("set_attr", |lua, this, (name, value): (String, Value)| {
			let value = match value {
				Value::Boolean(on) => AttrValue::from(on),
				Value::Integer(n) => AttrValue::from(n as f64),
				Value::Number(n) => AttrValue::from(n),
				Value::String(s) => AttrValue::from(s.to_string_lossy()),
				Value::Nil => AttrValue::from(false),
				other => {
					return Err(fail(tr!(
						"console.invalid_attribute_type",
						type_name = other.type_name()
					)));
				},
			};
			on_el(lua, this.0, move |_, cx, n| {
				cx.doc().set_attr(n, &name, value);
				Ok(())
			})
		});
		methods.add_method("remove_attr", |lua, this, name: String| {
			on_el(lua, this.0, move |_, cx, n| {
				cx.doc().remove_attr(n, &name);
				Ok(())
			})
		});
		methods.add_method("add_class", |lua, this, class: String| {
			on_el(lua, this.0, move |_, cx, n| {
				cx.doc().add_class(n, &class);
				Ok(())
			})
		});
		methods.add_method("remove_class", |lua, this, class: String| {
			on_el(lua, this.0, move |_, cx, n| {
				cx.doc().remove_class(n, &class);
				Ok(())
			})
		});
		methods.add_method("toggle_class", |lua, this, (class, on): (String, Option<bool>)| {
			on_el(lua, this.0, move |_, cx, n| {
				let doc = cx.doc();
				let on = on.unwrap_or_else(|| !doc.has_class(n, &class));
				doc.toggle_class(n, &class, on);
				Ok(on)
			})
		});
		methods.add_method("has_class", |lua, this, class: String| {
			on_el(lua, this.0, move |_, cx, n| Ok(cx.doc().has_class(n, &class)))
		});
		methods.add_method("style", |lua, this, property: String| {
			on_el(lua, this.0, move |_, cx, n| computed(cx.doc(), n, &property))
		});
		methods.add_method("set_style", |lua, this, (property, value): (String, Option<String>)| {
			on_el(lua, this.0, move |_, cx, n| {
				let doc = cx.doc();
				let value = value.unwrap_or_default();
				if property.starts_with("--") {
					if value.is_empty() {
						doc.style(n).clear_var(&property);
					} else {
						doc.style(n).var(&property, &value);
					}
					return Ok(());
				}
				let p = Property::from_name(&property).ok_or_else(|| {
					fail(tr!("console.unknown_property", property = format!("{property:?}")))
				})?;
				doc.style(n).text(p, &value);
				Ok(())
			})
		});
		methods.add_method("rect", |lua, this, ()| {
			let r = on_el(lua, this.0, |_, cx, n| Ok(cx.doc().rect(n).raw()))?;
			let t = lua.create_table()?;
			t.set("x", r.x)?;
			t.set("y", r.y)?;
			t.set("width", r.w)?;
			t.set("height", r.h)?;
			Ok(t)
		});
		methods.add_method("remove", |lua, this, ()| {
			on_el(lua, this.0, |_, cx, n| {
				let mut stack = vec![n];
				while let Some(at) = stack.pop() {
					for (kind, _) in cx.target.listeners(at) {
						cx.target.remove_listeners(at, kind);
					}
					stack.extend_from_slice(cx.doc().children(at));
				}
				cx.doc().remove(n);
				Ok(())
			})
		});
		methods.add_method("focus", |lua, this, ()| {
			on_el(lua, this.0, |_, cx, n| {
				let doc = cx.doc();
				doc.focus(n);
				Ok(doc.focused() == Some(n))
			})
		});
		methods.add_method("click", |lua, this, ()| {
			on_el(lua, this.0, |_, cx, n| Ok(cx.target.click(n)))
		});
		methods.add_method("scroll_into_view", |lua, this, ()| {
			on_el(lua, this.0, |_, cx, n| {
				cx.doc().scroll_into_view(n, ScrollBlock::Start);
				Ok(())
			})
		});
		methods.add_method("matches", |lua, this, sel: String| {
			selector(&sel)?;
			on_el(lua, this.0, move |_, cx, n| Ok(cx.doc().matches(n, &sel)))
		});
		methods.add_method("closest", |lua, this, sel: String| {
			selector(&sel)?;
			on_el(lua, this.0, move |_, cx, n| Ok(cx.doc().closest(n, &sel).map(El)))
		});
		methods.add_method("listeners", |lua, this, ()| {
			let list = on_el(lua, this.0, |_, cx, n| Ok(cx.target.listeners(n)))?;
			let out = lua.create_table()?;
			for (kind, capture) in list {
				let t = lua.create_table()?;
				t.set("type", format!("{kind:?}").to_ascii_lowercase())?;
				t.set("capture", capture)?;
				out.push(t)?;
			}
			Ok(out)
		});
	}
}

/// The computed value of `property` (a custom property's raw text; a
/// shorthand's as CSSOM serializes it, [`Property::shorthand_css`]) on
/// element `node`.
fn computed(doc: &mut Document, node: NodeId, property: &str) -> mlua::Result<Option<String>> {
	doc.resolve_pending_styles(node);
	let style = &doc.node(node).style().computed;
	if property.starts_with("--") {
		return Ok(style.vars.get(property).map(|v| v.to_string()));
	}
	let p = Property::from_name(property)
		.ok_or_else(|| fail(tr!("console.unknown_property", property = format!("{property:?}"))))?;
	let text = if p.is_shorthand() {
		let values: Vec<&css::Value> = p.longhands().iter().map(|&l| style.get(l)).collect();
		p.shorthand_css(&values).to_string()
	} else {
		style.get(p).css(p).to_string()
	};
	Ok(Some(text))
}

/// The inspected document (`document`).
#[derive(Clone, Copy, Debug)]
struct Doc;

impl UserData for Doc {
	fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
		fields.add_meta_field(MetaMethod::Type, "document");
		fields.add_field_method_get("body", |lua, _| with_doc(lua, |_, cx| Ok(El(cx.doc().body()))));
		fields.add_field_method_get("root", |lua, _| with_doc(lua, |_, cx| Ok(El(cx.doc().root()))));
		fields.add_field_method_get("focused", |lua, _| {
			with_doc(lua, |_, cx| Ok(cx.doc().focused().map(El)))
		});
	}

	fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
		methods.add_meta_method(MetaMethod::ToString, |_, _, ()| Ok("document"));
		methods
			.add_method("query", |lua, _, sel: String| with_doc(lua, move |_, cx| query(cx, &sel)));
		methods.add_method("query_all", |lua, _, sel: String| {
			with_doc(lua, move |_, cx| query_all(cx, &sel))
		});
		methods.add_method("sheets", |lua, _, ()| {
			let sheets = with_doc(lua, |_, cx| {
				Ok(cx
					.doc()
					.sheets()
					.into_iter()
					.map(|s| (s.name.to_owned(), s.rules, s.user_agent))
					.collect::<Vec<_>>())
			})?;
			let out = lua.create_table()?;
			for (name, rules, user_agent) in sheets {
				let t = lua.create_table()?;
				t.set("name", name)?;
				t.set("rules", rules)?;
				t.set("user_agent", user_agent)?;
				out.push(t)?;
			}
			Ok(out)
		});
		methods.add_method("sheet", |lua, _, name: String| {
			with_doc(lua, move |_, cx| {
				let found = cx.doc().sheets().iter().any(|s| s.name == name);
				Ok(found.then_some(Sheet(name)))
			})
		});
	}
}

/// A stylesheet of the inspected document (`document:sheet(name)`).
#[derive(Clone, Debug)]
struct Sheet(String);

impl UserData for Sheet {
	fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
		fields.add_meta_field(MetaMethod::Type, "sheet");
		fields.add_field_method_get("name", |_, this| Ok(this.0.clone()));
		fields.add_field_method_get("rules", |lua, this| {
			let name = this.0.clone();
			with_doc(lua, move |_, cx| {
				Ok(cx
					.doc()
					.sheets()
					.iter()
					.find(|s| s.name == name)
					.map(|s| s.rules))
			})
		});
		fields.add_field_method_get("user_agent", |lua, this| {
			let name = this.0.clone();
			with_doc(lua, move |_, cx| {
				Ok(cx
					.doc()
					.sheets()
					.iter()
					.any(|s| s.name == name && s.user_agent))
			})
		});
	}

	fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
		methods
			.add_meta_method(MetaMethod::ToString, |_, this, ()| Ok(format!("<sheet {}>", this.0)));
		methods.add_method("source", |lua, this, ()| {
			let name = this.0.clone();
			with_doc(lua, move |_, cx| {
				Ok(cx
					.doc()
					.sheets()
					.iter()
					.find(|s| s.name == name)
					.map(|s| s.source.to_owned()))
			})
		});
		methods.add_method("replace", |lua, this, source: String| {
			let name = this.0.clone();
			with_doc(lua, move |_, cx| Ok(cx.replace_sheet(&name, &source)))
		});
	}
}

/// A value without children.
fn plain(kind: ValueKind, text: &str) -> Remote {
	Remote { kind, text: text.to_owned(), node: None, id: None }
}

/// Keeps `value` for expansion; returns its handle.
fn keep(shared: &Shared, value: &Value) -> mlua::Result<u32> {
	let id = shared.next.get() + 1;
	shared.next.set(id);
	shared.objects.raw_set(id, value.clone())?;
	if id > KEEP {
		shared.objects.raw_set(id - KEEP, Value::Nil)?;
	}
	Ok(id)
}

/// `value` as the console shows it; `raw` prints strings unquoted.
fn remote(shared: &Shared, doc: &Document, value: &Value, raw: bool) -> mlua::Result<Remote> {
	Ok(match value {
		Value::Nil => plain(ValueKind::Nil, "nil"),
		Value::Boolean(b) => plain(ValueKind::Boolean, if *b { "true" } else { "false" }),
		Value::Integer(n) => plain(ValueKind::Number, &n.to_string()),
		Value::Number(n) => plain(ValueKind::Number, &number(*n)),
		Value::String(s) if raw => plain(ValueKind::Text, &s.to_string_lossy()),
		Value::String(s) => plain(ValueKind::String, &quoted(&s.to_string_lossy())),
		Value::Function(_) => plain(ValueKind::Function, "function"),
		Value::Table(t) => Remote {
			kind: ValueKind::Table,
			text: preview(doc, t),
			node: None,
			id:   Some(keep(shared, value)?),
		},
		Value::UserData(ud) => {
			if let Ok(el) = ud.borrow::<El>() {
				let node = el.0;
				let alive = doc.contains(node);
				let kids = alive
					&& doc
						.children(node)
						.iter()
						.any(|c| matches!(doc.node(*c).kind, NodeKind::Element(_)));
				Remote {
					kind: ValueKind::Element,
					text: node::describe(doc, node),
					node: alive.then_some(node),
					id:   if kids {
						Some(keep(shared, value)?)
					} else {
						None
					},
				}
			} else if ud.borrow::<Doc>().is_ok() {
				Remote {
					kind: ValueKind::Other,
					text: "document".to_owned(),
					node: None,
					id:   Some(keep(shared, value)?),
				}
			} else if let Ok(sheet) = ud.borrow::<Sheet>() {
				plain(ValueKind::Other, &format!("<sheet {}>", sheet.0))
			} else {
				plain(ValueKind::Other, "userdata")
			}
		},
		Value::LightUserData(p) if p.0.is_null() => plain(ValueKind::Nil, "null"),
		Value::Vector(v) => plain(
			ValueKind::Number,
			&format!(
				"vector({}, {}, {})",
				number(f64::from(v.x())),
				number(f64::from(v.y())),
				number(f64::from(v.z()))
			),
		),
		Value::Thread(_) => plain(ValueKind::Other, "thread"),
		Value::Buffer(b) => plain(ValueKind::Other, &format!("buffer({})", b.len())),
		Value::Error(e) => plain(ValueKind::Other, &e.to_string()),
		_ => plain(ValueKind::Other, "userdata"),
	})
}

/// A short preview of `table`: `{1, 2, 3}`, `{a = 1, b = "x", …}`.
fn preview(doc: &Document, table: &Table) -> String {
	let entries = sorted_pairs(table);
	let len = table.raw_len();
	let mut out = String::from("{");
	for (i, (key, value)) in entries.iter().take(PREVIEW).enumerate() {
		if i > 0 {
			out.push_str(", ");
		}
		if array_index(key, len).is_none() {
			out.push_str(&key_text(key));
			out.push_str(" = ");
		}
		out.push_str(&short(doc, value));
	}
	if entries.len() > PREVIEW {
		out.push_str(", …");
	}
	out.push('}');
	out
}

/// A value inside a preview.
fn short(doc: &Document, value: &Value) -> String {
	match value {
		Value::String(s) => {
			let s = s.to_string_lossy();
			if s.chars().count() > SHORT {
				let cut: String = s.chars().take(SHORT).collect();
				quoted(&format!("{cut}…"))
			} else {
				quoted(&s)
			}
		},
		Value::Table(_) => "{…}".to_owned(),
		Value::UserData(ud) => match ud.borrow::<El>() {
			Ok(el) => node::describe(doc, el.0),
			Err(_) => "userdata".to_owned(),
		},
		Value::Function(_) => "function".to_owned(),
		Value::Integer(n) => n.to_string(),
		Value::Number(n) => number(*n),
		Value::Boolean(b) => b.to_string(),
		Value::Nil => "nil".to_owned(),
		_ => value.type_name().to_owned(),
	}
}

/// Bounded state for [`deep`].
struct Deep {
	/// Serialized output so far.
	out:       String,
	/// Active ancestor table pointers (cycle detection).
	seen:      Vec<usize>,
	/// Values visited so far.
	nodes:     usize,
	/// Maximum values to visit before truncating.
	max_nodes: usize,
	/// Evaluation deadline, checked periodically so serialization cannot
	/// outrun [`BUDGET`].
	deadline:  Option<Instant>,
	/// Set once [`COPY_MAX_BYTES`] or `max_nodes` is reached.
	truncated: bool,
}

impl Deep {
	/// Creates a fresh serialization state with `deadline`.
	const fn new(deadline: Option<Instant>) -> Self {
		Self {
			out: String::new(),
			seen: Vec::new(),
			nodes: 0,
			max_nodes: COPY_MAX_NODES,
			deadline,
			truncated: false,
		}
	}

	/// Whether the output byte or visited-node budget is spent.
	const fn exhausted(&self) -> bool {
		self.truncated || self.nodes >= self.max_nodes || self.out.len() >= COPY_MAX_BYTES
	}

	/// Checks the evaluation deadline and counts one visited value.
	fn visit(&mut self) -> mlua::Result<bool> {
		if self.nodes & 0xff == 0
			&& let Some(at) = self.deadline
			&& Instant::now() >= at
		{
			return Err(fail(tr!("console.timeout", seconds = BUDGET.as_secs_f32())));
		}
		if self.exhausted() {
			self.truncated = true;
			return Ok(false);
		}
		self.nodes += 1;
		Ok(true)
	}

	/// Appends `text`, truncating at [`COPY_MAX_BYTES`] if it would exceed the
	/// cap.
	fn push(&mut self, text: &str) -> bool {
		if self.truncated {
			return false;
		}
		let rem = COPY_MAX_BYTES.saturating_sub(self.out.len());
		if text.len() <= rem {
			self.out.push_str(text);
			return true;
		}
		let cut = text.floor_char_boundary(rem);
		self.out.push_str(&text[..cut]);
		self.truncated = true;
		false
	}
}

/// Appends a whole value as text (`copy` of a table), nested tables to depth 4,
/// bounded by [`COPY_MAX_BYTES`], [`COPY_MAX_NODES`] and `state.deadline`.
fn deep(doc: &Document, value: &Value, depth: usize, state: &mut Deep) -> mlua::Result<()> {
	if !state.visit()? {
		return Ok(());
	}
	let Value::Table(table) = value else {
		let text = match value {
			Value::String(s) => quoted(&s.to_string_lossy()),
			other => short(doc, other),
		};
		state.push(&text);
		return Ok(());
	};
	let id = table.to_pointer().addr();
	if state.seen.contains(&id) {
		state.push("<cycle>");
		return Ok(());
	}
	if depth >= 4 {
		state.push("{…}");
		return Ok(());
	}
	state.seen.push(id);
	if !state.push("{") {
		state.seen.pop();
		return Ok(());
	}
	let len = table.raw_len();
	let remaining = state.max_nodes.saturating_sub(state.nodes);
	let (entries, more) = sorted_pairs_limited(table, remaining);
	let mut wrote_any = false;
	for (key, value) in &entries {
		if state.exhausted() {
			state.truncated = true;
			break;
		}
		if wrote_any && !state.push(", ") {
			break;
		}
		if array_index(key, len).is_none() {
			let kt = key_text(key);
			if !state.push(&kt) || !state.push(" = ") {
				break;
			}
		}
		deep(doc, value, depth + 1, state)?;
		wrote_any = true;
	}
	if more {
		state.truncated = true;
	}
	if state.truncated {
		if wrote_any {
			state.out.push_str(", …");
		} else {
			state.out.push('…');
		}
	}
	state.out.push('}');
	state.seen.pop();
	Ok(())
}

/// `table`'s entries: the array part in order, then string keys sorted,
/// then the rest.
fn sorted_pairs(table: &Table) -> Vec<(Value, Value)> {
	sorted_pairs_limited(table, usize::MAX).0
}

/// Up to `limit` entries of `table`, sorted like [`sorted_pairs`], plus
/// whether more entries were left unread.
fn sorted_pairs_limited(table: &Table, limit: usize) -> (Vec<(Value, Value)>, bool) {
	let len = table.raw_len();
	let mut entries = Vec::new();
	let mut more = false;
	for pair in table.pairs::<Value, Value>().flatten() {
		if entries.len() == limit {
			more = true;
			break;
		}
		entries.push(pair);
	}
	entries.sort_by_cached_key(|(key, _)| {
		if let Some(index) = array_index(key, len) {
			return (0, format!("{index:020}"));
		}
		match key {
			Value::String(s) => (1, s.to_string_lossy()),
			_ => (2, format!("{key:?}")),
		}
	});
	(entries, more)
}

/// A table key as written in a constructor: `name`, `["two words"]`, `[3]`.
fn key_text(key: &Value) -> String {
	match key {
		Value::String(s) => {
			let s = s.to_string_lossy();
			let ident = !s.is_empty()
				&& !KEYWORDS.contains(&s.as_str())
				&& s
					.chars()
					.enumerate()
					.all(|(n, c)| c == '_' || c.is_ascii_alphabetic() || (n > 0 && c.is_ascii_digit()));
			if ident {
				syntax::restore(&s)
			} else {
				format!("[{}]", quoted(&s))
			}
		},
		Value::Integer(n) => n.to_string(),
		Value::Number(n) => number(*n),
		other => format!("[{}]", other.type_name()),
	}
}

/// The array index `key` stands for in a table of border `len`.
fn array_index(key: &Value, len: usize) -> Option<usize> {
	let index = match key {
		Value::Integer(n) => usize::try_from(*n).ok()?,
		Value::Number(n) if n.is_finite() && n.fract() == 0.0 && *n > 0.0 => *n as usize,
		_ => return None,
	};
	(index > 0 && index <= len).then_some(index)
}

/// `text` as a Luau string literal.
fn quoted(text: &str) -> String {
	format!("{text:?}")
}

/// A number the way Luau prints it, without float noise (`0.1`, `1e+20`).
fn number(value: f64) -> String {
	if !value.is_finite() {
		return if value.is_nan() {
			"nan".to_owned()
		} else if value > 0.0 {
			"inf".to_owned()
		} else {
			"-inf".to_owned()
		};
	}
	if value.fract() == 0.0 && value.abs() < 1e15 {
		return format!("{value:.0}");
	}
	let text = format!("{value}");
	if text.len() > 18 {
		format!("{value:e}")
	} else {
		text
	}
}

/// `node`'s markup (`copy` of an element).
fn outer_html(doc: &Document, node: NodeId) -> String {
	let mut out = String::new();
	markup(doc, node, &mut out);
	out
}

/// Appends `node`'s markup to `out`.
fn markup(doc: &Document, node: NodeId, out: &mut String) {
	let n = doc.node(node);
	if n.pseudo.is_some() {
		return;
	}
	match &n.kind {
		NodeKind::Text(text) => out.push_str(&escape(text, false)),
		NodeKind::Element(tag) => {
			let name = tag.name();
			let _ = write!(out, "<{name}");
			if !n.classes.is_empty() {
				let classes: Vec<String> = n.classes.iter().map(|c| c.text().to_string()).collect();
				let _ = write!(out, " class=\"{}\"", escape(&classes.join(" "), true));
			}
			for (attr, value) in &n.attrs {
				match value.text() {
					Some(text) if !matches!(value, AttrValue::Bool(true)) => {
						let _ = write!(out, " {}=\"{}\"", attr.text(), escape(&text, true));
					},
					Some(_) => {
						let _ = write!(out, " {}", attr.text());
					},
					None => {},
				}
			}
			out.push('>');
			for child in doc.children(node) {
				markup(doc, *child, out);
			}
			let _ = write!(out, "</{name}>");
		},
	}
}

/// `text` with markup characters escaped (and quotes, in an attribute).
fn escape(text: &str, attr: bool) -> String {
	let mut out = String::with_capacity(text.len());
	for c in text.chars() {
		match c {
			'&' => out.push_str("&amp;"),
			'<' => out.push_str("&lt;"),
			'>' => out.push_str("&gt;"),
			'"' if attr => out.push_str("&quot;"),
			c => out.push(c),
		}
	}
	out
}

/// The global names: the user's, the `$` names and the API's, keywords.
fn global_names(lua: &Lua) -> Vec<String> {
	let globals = lua.globals();
	let mut names = table_keys(&globals);
	if let Some(meta) = globals.metatable()
		&& let Ok(Value::Table(shared)) = meta.raw_get::<Value>("__index")
	{
		names.extend(table_keys(&shared));
	}
	names.extend(KEYWORDS.iter().map(|k| (*k).to_owned()));
	names
}

/// `table`'s string keys.
fn table_keys(table: &Table) -> Vec<String> {
	table
		.pairs::<Value, Value>()
		.flatten()
		.filter_map(|(k, _)| match k {
			Value::String(s) => Some(s.to_string_lossy()),
			_ => None,
		})
		.collect()
}

/// What the expression `base` (before a `.` or `:`) evaluates to, without
/// running code: a name path (`document.body`, `$0.parent`), or a call of
/// a known element or sheet lookup (`$("#app")`, `el:closest("li")`).
fn resolve(lua: &Lua, base: &str) -> mlua::Result<Value> {
	if let Some(open) = base.ends_with(')').then(|| call_start(base)).flatten() {
		let callee = &base[..open];
		let name_start = callee
			.rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
			.map_or_default(|i| i + 1);
		let value = match &callee[name_start..] {
			"$" | "query" | "closest" => Value::UserData(lua.create_userdata(El(NodeId::default()))?),
			"sheet" => Value::UserData(lua.create_userdata(Sheet(String::new()))?),
			_ => Value::Nil,
		};
		return Ok(value);
	}
	let path = syntax::rewrite(base);
	let mut parts = path.split('.');
	let first = parts.next().unwrap_or_default();
	if first.is_empty() || first.contains(['(', '[', ':']) {
		return Ok(Value::Nil);
	}
	let mut value: Value = lua.globals().get(first)?;
	for part in parts {
		value = match &value {
			Value::Table(t) => t.get(part)?,
			Value::UserData(ud) => ud.get(part).unwrap_or(Value::Nil),
			_ => Value::Nil,
		};
	}
	Ok(value)
}

/// Where the call group closing `text` opens.
fn call_start(text: &str) -> Option<usize> {
	let mut depth = 0usize;
	for (i, c) in text.char_indices().rev() {
		match c {
			')' => depth += 1,
			'(' => {
				depth -= 1;
				if depth == 0 {
					return Some(i);
				}
			},
			_ => {},
		}
	}
	None
}

/// The members of `value` after `sep` (`.` fields and keys, `:` methods).
fn member_names(lua: &Lua, value: &Value, sep: char) -> Vec<String> {
	let pick = |fields: &[&str], methods: &[&str]| {
		let list = if sep == ':' { methods } else { fields };
		list.iter().map(|s| (*s).to_owned()).collect()
	};
	match value {
		Value::Table(t) => {
			let mut names = table_keys(t);
			if let Some(Ok(Value::Table(index))) = t.metatable().map(|m| m.raw_get::<Value>("__index"))
			{
				names.extend(table_keys(&index));
			}
			names
		},
		Value::String(_) if sep == ':' => lua
			.globals()
			.get::<Table>("string")
			.map_or_default(|t| table_keys(&t)),
		Value::UserData(ud) if ud.borrow::<El>().is_ok() => pick(EL_FIELDS, EL_METHODS),
		Value::UserData(ud) if ud.borrow::<Doc>().is_ok() => pick(DOC_FIELDS, DOC_METHODS),
		Value::UserData(ud) if ud.borrow::<Sheet>().is_ok() => pick(SHEET_FIELDS, SHEET_METHODS),
		_ => Vec::new(),
	}
}

/// An error as the console shows it.
fn error_out(e: &Error) -> Out {
	let (message, trace) = describe(e);
	Out::Error { message: syntax::restore(&message), trace }
}

/// An error's message (innermost cause) and stack.
fn describe(e: &Error) -> (String, Vec<String>) {
	match e {
		Error::CallbackError { traceback, cause } => {
			let (message, mut trace) = describe(cause);
			if trace.is_empty() {
				trace = trace_lines(traceback);
			}
			(message, trace)
		},
		Error::WithContext { context, cause } => {
			let (message, trace) = describe(cause);
			(format!("{context}: {message}"), trace)
		},
		Error::RuntimeError(text) | Error::SyntaxError { message: text, .. } => split(text),
		Error::MemoryError(_) => (tr!("console.out_of_memory", limit = MEMORY >> 20), Vec::new()),
		other => (other.to_string(), Vec::new()),
	}
}

/// A message with an appended stack traceback, apart.
fn split(text: &str) -> (String, Vec<String>) {
	match text.split_once("stack traceback:") {
		Some((message, trace)) => (message.trim().to_owned(), trace_lines(trace)),
		None => (text.trim().to_owned(), Vec::new()),
	}
}

/// The console's frames of a traceback.
fn trace_lines(trace: &str) -> Vec<String> {
	trace
		.lines()
		.map(str::trim)
		.filter(|l| l.starts_with("console:"))
		.map(syntax::restore)
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_document_is_unreachable_outside_a_request_and_libraries_are_read_only() {
		let repl = Repl::new().expect("the VM starts");
		let error = repl
			.lua
			.load("return document.body")
			.eval::<Value>()
			.expect_err("no request runs");
		assert!(error.to_string().contains(tr!(NO_DOCUMENT).as_ref()), "{error}");
		assert!(repl.lua.load("string.upper = nil").exec().is_err(), "sandboxed");
	}

	#[test]
	fn deep_respects_an_expired_deadline() {
		let repl = Repl::new().expect("the VM starts");
		let value = repl
			.lua
			.load("return {1, 2, 3}")
			.eval::<Value>()
			.expect("table");
		let doc = Document::new();
		let mut state = Deep::new(Some(Instant::now()));
		let err = deep(&doc, &value, 0, &mut state).expect_err("expired deadline must fail");
		let expected = tr!("console.timeout", seconds = BUDGET.as_secs_f32());
		assert!(err.to_string().contains(expected.as_str()), "{err}");
	}

	#[test]
	fn deep_stops_at_node_cap_without_dangling_key() {
		let repl = Repl::new().expect("the VM starts");
		let value = repl
			.lua
			.load("return {a = {1, 2, 3}, b = 1, c = 2}")
			.eval::<Value>()
			.expect("table");
		let doc = Document::new();
		let mut state = Deep { max_nodes: 5, ..Deep::new(None) };
		deep(&doc, &value, 0, &mut state).expect("truncates cleanly");
		assert!(state.truncated);
		assert_eq!(state.out, "{a = {1, 2, 3}, …}");
	}
}
