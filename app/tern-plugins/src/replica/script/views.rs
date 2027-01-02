//! A script's capability views and windowed lists (`ui.cap`, `ui.vlist`,
//! `ui.vgrid`, `ui.reveal`) plus the typed primitive bindings (`ui.drag`,
//! `ui.anchor`, `ui.layer`, `ui.canvas`, `ui.icon`). Views are host-owned: the
//! script holds opaque handles, lists pull only the rows around the viewport,
//! and the row hook renders just the rows that entered the window or changed.

use std::{
	cell::{Cell, RefCell},
	collections::{HashMap, HashSet},
	rc::Rc,
};

use mlua::{AnyUserData, Function, Lua, Table, UserData, UserDataMethods, Value};
use serde_json::Value as Json;

use super::{
	super::{
		UiOp,
		cap::{Caps, Inbox, Reply, View},
		drag::{Axis, Dragging},
		draw::{Draw, DrawList, Ink, Stroke},
		layer::{Anchoring, Layering},
		rows::{MAX_LEN, MAX_WINDOW, Window},
		slider::{MAX_STEPS, SliderSpec},
		swipe::Swiping,
	},
	Script,
};
use crate::api::json;

/// Operation sink shared with the other bindings (`cost`, op).
pub(super) type Push = Rc<dyn Fn(usize, UiOp) -> mlua::Result<()>>;
/// Re-reads the instance's views after a provider published.
pub(super) type Wake = Rc<crate::replica::cap::Wake>;

/// Rows a list renders before its viewport is known.
const INITIAL: usize = 64;
/// Most views, subscriptions or bound lists one script holds.
const MAX_OPEN: usize = 64;

struct Open {
	cap:    String,
	view:   Rc<dyn View>,
	handle: AnyUserData,
}

struct List {
	view:    u32,
	stride:  u16,
	columns: u16,
	wanted:  Option<(usize, usize)>,
	shown:   Window,
	seen:    u64,
	dirty:   bool,
}

#[derive(Clone, PartialEq)]
enum Subject {
	View(u32),
	Cap(String),
}

#[derive(Default)]
pub(super) struct Views {
	caps:     Caps,
	wake:     RefCell<Option<Wake>>,
	next:     Cell<u32>,
	open:     RefCell<HashMap<u32, Open>>,
	lists:    RefCell<HashMap<String, List>>,
	subs:     RefCell<Vec<(Subject, u64)>>,
	inbox:    Inbox,
	ticket:   Cell<u64>,
	/// Parent of every key, to drop bindings under removed or retired nodes.
	parents:  RefCell<HashMap<String, String>>,
	flushing: Cell<bool>,
	drivers:  RefCell<Option<(Function, Function)>>,
}

/// Opaque view handle; meaningful only in the VM that opened it.
pub(super) struct Handle(u32);
impl UserData for Handle {
	fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
		m.add_method("len", |lua, h, ()| Ok(views(lua)?.view(h.0)?.len()));
		m.add_method("revision", |lua, h, ()| Ok(views(lua)?.view(h.0)?.revision()));
		m.add_method("index", |lua, h, key: u64| Ok(views(lua)?.view(h.0)?.index_of(key)));
	}
}

fn views(lua: &Lua) -> mlua::Result<Rc<Views>> {
	lua.app_data_ref::<Rc<Views>>()
		.map(|v| v.clone())
		.ok_or_else(|| mlua::Error::runtime("views unavailable"))
}

fn handle_id(h: &AnyUserData) -> mlua::Result<u32> {
	Ok(h.borrow::<Handle>()?.0)
}

fn subject(v: &Value) -> mlua::Result<Subject> {
	match v {
		Value::String(s) => Ok(Subject::Cap(s.to_str()?.to_string())),
		Value::UserData(h) => Ok(Subject::View(handle_id(h)?)),
		_ => Err(mlua::Error::runtime("expected a view handle or capability name")),
	}
}

fn err(e: String) -> mlua::Error {
	mlua::Error::runtime(e)
}

impl Views {
	pub(super) fn new(caps: Caps) -> Self {
		Self { caps, ..Self::default() }
	}

	pub(super) fn listen(&self, wake: Wake) {
		*self.wake.borrow_mut() = Some(wake);
	}

	/// Runs `f` as the user's activation: capability writes may proceed.
	pub(super) fn gesture<R>(&self, f: impl FnOnce() -> R) -> R {
		self.caps.access().during_gesture(f)
	}

	fn hear(&self, cap: &dyn crate::replica::cap::Capability) {
		if let Some(wake) = &*self.wake.borrow() {
			cap.signal().listen(wake);
		}
	}

	fn view(&self, id: u32) -> mlua::Result<Rc<dyn View>> {
		let open = self.open.borrow();
		let o = open
			.get(&id)
			.ok_or_else(|| mlua::Error::runtime("view closed"))?;
		self.caps.get(&o.cap).map_err(err)?;
		Ok(o.view.clone())
	}

	fn revision(&self, s: &Subject) -> Option<u64> {
		match s {
			Subject::View(id) => self.view(*id).ok().map(|v| v.revision()),
			Subject::Cap(name) => self.caps.get(name).ok().map(|c| c.revision()),
		}
	}

	pub(super) fn is_list(&self, key: &str) -> bool {
		self.lists.borrow().contains_key(key)
	}

	/// The viewport of `list` asks for items `value` ("start end").
	pub(super) fn want(&self, list: &str, value: &str) {
		let mut parts = value.split(' ').filter_map(|s| s.parse::<usize>().ok());
		if let (Some(a), Some(b)) = (parts.next(), parts.next())
			&& let Some(l) = self.lists.borrow_mut().get_mut(list)
			&& a <= b
		{
			l.wanted = Some((a, b));
			l.dirty = true;
		}
	}

	/// Follow structure; forget lists inside removed nodes.
	fn observe(&self, ops: &[UiOp]) {
		let mut parents = self.parents.borrow_mut();
		let mut gone = HashSet::new();
		for op in ops {
			match op {
				UiOp::El(k, p, _) | UiOp::Insert(k, p, _) => {
					if parents.len() < super::super::MAX_NODES * 2 || parents.contains_key(k) {
						parents.insert(k.clone(), p.clone());
					}
				},
				UiOp::Remove(k) => {
					gone.insert(k.clone());
				},
				_ => {},
			}
		}
		self.remove_subtrees(&mut parents, gone);
	}

	/// Resolve descendants against the final parent links, including moves
	/// out of a retiring subtree and rows belonging to nested lists. Removing
	/// a parent during the walk would cut off the ancestry of later keys.
	fn remove_subtrees(&self, parents: &mut HashMap<String, String>, mut gone: HashSet<String>) {
		if gone.is_empty() {
			return;
		}
		let descendants: Vec<_> = parents
			.iter()
			.filter(|(key, parent)| {
				if gone.contains(key.as_str()) {
					return false;
				}
				let mut at = parent.as_str();
				for _ in 0..256 {
					if at.is_empty() {
						break;
					}
					if gone.contains(at) {
						return true;
					}
					let Some(next) = parents.get(at) else { break };
					at = next;
				}
				false
			})
			.map(|(key, _)| key.clone())
			.collect();
		gone.extend(descendants);
		let mut lists = self.lists.borrow_mut();
		for key in gone {
			lists.remove(&key);
			parents.remove(&key);
		}
	}

	/// Settle what changed since the last hook: answered calls, published
	/// revisions, and the windows of bound lists.
	pub(super) fn flush(&self, script: &Script, ops: &mut Vec<UiOp>) -> Result<(), String> {
		if self.flushing.replace(true) {
			return Ok(());
		}
		struct Reset<'a>(&'a Cell<bool>);
		impl Drop for Reset<'_> {
			fn drop(&mut self) {
				self.0.set(false);
			}
		}
		let _reset = Reset(&self.flushing);
		self.observe(ops);
		let lua = &script.lua;
		let hook = |name: &str| {
			script
				.hooks
				.raw_get::<Option<Function>>(name)
				.map_err(|e| e.to_string())
		};
		let replies = std::mem::take(&mut *self.inbox.borrow_mut());
		if let Some(f) = hook("reply")?.filter(|_| !replies.is_empty()) {
			for (ticket, result) in replies {
				let (ok, value) = match result {
					Ok(v) => (true, json::from_json(lua, &v).map_err(|e| e.to_string())?),
					Err(e) => (false, Value::String(lua.create_string(&e).map_err(|e| e.to_string())?)),
				};
				let more = script.run("reply", f.clone(), (script.api.clone(), ticket, ok, value))?;
				self.observe(&more);
				ops.extend(more);
			}
		}
		let changed: Vec<(Subject, u64)> = {
			let mut subs = self.subs.borrow_mut();
			subs.retain(|(s, _)| self.revision(s).is_some());
			subs
				.iter_mut()
				.filter_map(|(s, last)| {
					let rev = self.revision(s)?;
					(rev != *last).then(|| {
						*last = rev;
						(s.clone(), rev)
					})
				})
				.collect()
		};
		if let Some(f) = hook("changed")?.filter(|_| !changed.is_empty()) {
			for (s, rev) in changed {
				let subject = match &s {
					Subject::Cap(name) => {
						Value::String(lua.create_string(name).map_err(|e| e.to_string())?)
					},
					Subject::View(id) => match self.open.borrow().get(id) {
						Some(o) => Value::UserData(o.handle.clone()),
						None => continue,
					},
				};
				let more = script.run("changed", f.clone(), (script.api.clone(), subject, rev))?;
				self.observe(&more);
				ops.extend(more);
			}
		}
		let mut keys: Vec<String> = self.lists.borrow().keys().cloned().collect();
		keys.sort_unstable();
		for list in keys {
			self.window(script, &list, ops)?;
		}
		Ok(())
	}

	/// Re-window one list when its view, binding or viewport changed.
	fn window(&self, script: &Script, list: &str, ops: &mut Vec<UiOp>) -> Result<(), String> {
		let (view, next, old) = {
			let lists = self.lists.borrow();
			let Some(l) = lists.get(list) else {
				return Ok(());
			};
			let view = self.view(l.view).map_err(|e| e.to_string())?;
			let rev = view.revision();
			if !l.dirty && rev == l.seen {
				return Ok(());
			}
			let len = view.len();
			if len > MAX_LEN as usize {
				return Err("virtual list exceeds its length limit".into());
			}
			let span = usize::from(l.columns).max(1);
			let (a, b) = l
				.wanted
				.unwrap_or((l.shown.start as usize, l.shown.start as usize + INITIAL * span));
			let a = a.min(len) / span * span;
			let b = b.min(len).max(a).min(a + MAX_WINDOW);
			let keys: Vec<(u64, u64)> = (a..b).map(|i| view.key(i)).collect();
			let next =
				Window { stride: l.stride, columns: l.columns, len: len as u32, start: a as u32, keys };
			(view, next, l.shown.clone())
		};
		{
			let mut lists = self.lists.borrow_mut();
			let l = lists.get_mut(list).unwrap();
			l.dirty = false;
			l.seen = view.revision();
			if next == old {
				return Ok(());
			}
			l.shown = next.clone();
		}
		let before: HashMap<u64, u64> = old.keys.iter().copied().collect();
		let now: HashSet<u64> = next.keys.iter().map(|k| k.0).collect();
		let lua = &script.lua;
		let (rows, retire) = self.drivers(lua).map_err(|e| e.to_string())?;
		let gone: Vec<u64> = old
			.keys
			.iter()
			.map(|k| k.0)
			.filter(|k| !now.contains(k))
			.collect();
		if !gone.is_empty() {
			let dead = gone.iter().map(|k| Window::node_key(list, *k)).collect();
			self.remove_subtrees(&mut self.parents.borrow_mut(), dead);
			if let Some(f) = script
				.hooks
				.raw_get::<Option<Function>>("retire")
				.map_err(|e| e.to_string())?
			{
				let t = lua
					.create_sequence_from(
						gone
							.iter()
							.map(|k| {
								let row = lua.create_table()?;
								row.raw_push(Window::node_key(list, *k))?;
								row.raw_push(*k)?;
								Ok::<_, mlua::Error>(row)
							})
							.collect::<mlua::Result<Vec<_>>>()
							.map_err(|e| e.to_string())?,
					)
					.map_err(|e| e.to_string())?;
				let more = script.run("retire", retire, (f, script.api.clone(), list, t))?;
				self.observe(&more);
				ops.extend(more);
			}
		}
		{
			let mut parents = self.parents.borrow_mut();
			for (k, _) in &next.keys {
				parents.insert(Window::node_key(list, *k), list.to_owned());
			}
		}
		ops.push(UiOp::Rows(list.to_owned(), next.clone()));
		let Some(f) = script
			.hooks
			.raw_get::<Option<Function>>("row")
			.map_err(|e| e.to_string())?
		else {
			return Ok(());
		};
		let start = next.start as usize;
		let fresh = next
			.keys
			.iter()
			.enumerate()
			.filter(|(_, (k, stamp))| before.get(k) != Some(stamp))
			.map(|(o, (k, _))| {
				let row = lua.create_table()?;
				row.raw_push(Window::node_key(list, *k))?;
				row.raw_push(*k)?;
				row.raw_push(json::from_json(lua, &view.row(start + o))?)?;
				row.raw_push(start + o)?;
				Ok::<_, mlua::Error>(row)
			})
			.collect::<mlua::Result<Vec<_>>>()
			.map_err(|e| e.to_string())?;
		if fresh.is_empty() {
			return Ok(());
		}
		let t = lua.create_sequence_from(fresh).map_err(|e| e.to_string())?;
		let more = script.run("row", rows, (f, script.api.clone(), list, t))?;
		self.observe(&more);
		ops.extend(more);
		Ok(())
	}

	/// One Lua call renders a whole batch of rows under one budget.
	fn drivers(&self, lua: &Lua) -> mlua::Result<(Function, Function)> {
		if let Some(d) = &*self.drivers.borrow() {
			return Ok(d.clone());
		}
		let rows = lua
			.load(
				"local hook, ui, list, rows = ...\nfor i = 1, #rows do local r = rows[i]; hook(ui, \
				 list, r[1], r[2], r[3], r[4]) end",
			)
			.set_name("tern.rows")
			.into_function()?;
		let retire = lua
			.load(
				"local hook, ui, list, rows = ...\nfor i = 1, #rows do local r = rows[i]; hook(ui, \
				 list, r[1], r[2]) end",
			)
			.set_name("tern.retire")
			.into_function()?;
		*self.drivers.borrow_mut() = Some((rows.clone(), retire.clone()));
		Ok((rows, retire))
	}
}

fn opts(t: &Option<Table>) -> Option<&Table> {
	t.as_ref()
}

fn ink(v: Option<String>) -> mlua::Result<Option<Ink>> {
	v.map(|s| Ink::parse(&s).map_err(err)).transpose()
}

fn unit(v: f64) -> i32 {
	(v * 100.0)
		.round()
		.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

/// Parse `ui.canvas` items: `{"rect", x, y, w, h, fill=, stroke=, width=,
/// radius=, hit=}`, `{"path", d, fill=, stroke=, width=, hit=}`,
/// `{"text", x, y, text, size=, weight=, ink=, hit=}`, `{"image", x, y, w, h,
/// name, radius=, hit=}`, `{"clip", x, y, w, h, items, radius=}` and
/// `{"transform", {a, b, c, d, e, f}, items}`.
fn draw_list(items: Table) -> mlua::Result<DrawList> {
	let list = DrawList { items: draw_items(items, 0)? };
	list.validate().map_err(err)?;
	Ok(list)
}

fn draw_items(items: Table, depth: usize) -> mlua::Result<Vec<Draw>> {
	if depth > crate::replica::draw::MAX_DEPTH {
		return Err(mlua::Error::runtime("draw list nests too deep"));
	}
	let mut out = Vec::new();
	for item in items.sequence_values::<Table>() {
		let item = item?;
		let kind: String = item.raw_get(1)?;
		let hit = item.get::<Option<String>>("hit")?.unwrap_or_default();
		let stroke = match item.get::<Option<String>>("stroke")? {
			Some(s) => Some(Stroke {
				ink:   Ink::parse(&s).map_err(err)?,
				width: unit(item.get::<Option<f64>>("width")?.unwrap_or(1.0)),
			}),
			None => None,
		};
		let fill = ink(item.get("fill")?)?;
		out.push(match kind.as_str() {
			"rect" => Draw::Rect {
				rect: [
					unit(item.raw_get(2)?),
					unit(item.raw_get(3)?),
					unit(item.raw_get(4)?),
					unit(item.raw_get(5)?),
				],
				radius: unit(item.get::<Option<f64>>("radius")?.unwrap_or(0.0)),
				fill,
				stroke,
				hit,
			},
			"path" => Draw::Path { d: item.raw_get(2)?, fill, stroke, hit },
			"text" => Draw::Text {
				at: [unit(item.raw_get(2)?), unit(item.raw_get(3)?)],
				text: item.raw_get(4)?,
				size: unit(item.get::<Option<f64>>("size")?.unwrap_or(13.0)),
				weight: item.get::<Option<u16>>("weight")?.unwrap_or(400),
				ink: Ink::parse(
					&item
						.get::<Option<String>>("ink")?
						.unwrap_or_else(|| "currentColor".into()),
				)
				.map_err(err)?,
				hit,
			},
			"image" => Draw::Image {
				rect: [
					unit(item.raw_get(2)?),
					unit(item.raw_get(3)?),
					unit(item.raw_get(4)?),
					unit(item.raw_get(5)?),
				],
				radius: unit(item.get::<Option<f64>>("radius")?.unwrap_or(0.0)),
				image: item.raw_get(6)?,
				hit,
			},
			"clip" => Draw::Clip {
				rect:   [
					unit(item.raw_get(2)?),
					unit(item.raw_get(3)?),
					unit(item.raw_get(4)?),
					unit(item.raw_get(5)?),
				],
				radius: unit(item.get::<Option<f64>>("radius")?.unwrap_or(0.0)),
				items:  draw_items(item.raw_get(6)?, depth + 1)?,
			},
			"transform" => {
				let m: Table = item.raw_get(2)?;
				let linear = |i: usize| -> mlua::Result<i32> {
					let v: f64 = m.raw_get(i)?;
					Ok((v * 10_000.0)
						.round()
						.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32)
				};
				Draw::Transform {
					matrix: [
						linear(1)?,
						linear(2)?,
						linear(3)?,
						linear(4)?,
						unit(m.raw_get(5)?),
						unit(m.raw_get(6)?),
					],
					items:  draw_items(item.raw_get(3)?, depth + 1)?,
				}
			},
			_ => return Err(mlua::Error::runtime(format!("unknown draw item: {kind}"))),
		});
		if out.len() > crate::replica::draw::MAX_ITEMS {
			return Err(mlua::Error::runtime("draw list exceeds item limit"));
		}
	}
	Ok(out)
}

/// Install `ui.cap` and the typed primitive bindings.
pub(super) fn bind(lua: &Lua, api: &Table, views: &Rc<Views>, push: Push) -> mlua::Result<()> {
	lua.set_app_data(views.clone());
	let cap = lua.create_table()?;
	let v = views.clone();
	cap.raw_set(
		"open",
		lua.create_function(move |lua, (name, params): (String, Option<Value>)| {
			let c = v.caps.get(&name).map_err(err)?;
			if v.open.borrow().len() >= MAX_OPEN {
				return Err(mlua::Error::runtime("too many open views"));
			}
			let params = params.map_or(Ok(Json::Null), |p| json::to_json(&p))?;
			let view = c.open(&v.caps.access(), &params).map_err(err)?;
			v.hear(c.as_ref());
			let id = v.next.get() + 1;
			v.next.set(id);
			let handle = lua.create_userdata(Handle(id))?;
			v.open
				.borrow_mut()
				.insert(id, Open { cap: name, view, handle: handle.clone() });
			Ok(handle)
		})?,
	)?;
	let v = views.clone();
	cap.raw_set(
		"close",
		lua.create_function(move |_, h: AnyUserData| {
			let id = handle_id(&h)?;
			v.open.borrow_mut().remove(&id);
			v.subs.borrow_mut().retain(|(s, _)| *s != Subject::View(id));
			Ok(())
		})?,
	)?;
	let v = views.clone();
	cap.raw_set(
		"request",
		lua.create_function(move |lua, (name, op, args): (String, String, Option<Value>)| {
			let c = v.caps.get(&name).map_err(err)?;
			let args = args.map_or(Ok(Json::Null), |a| json::to_json(&a))?;
			json::from_json(lua, &c.request(&v.caps.access(), &op, &args).map_err(err)?)
		})?,
	)?;
	let v = views.clone();
	cap.raw_set(
		"call",
		lua.create_function(move |_, (name, op, args): (String, String, Option<Value>)| {
			let c = v.caps.get(&name).map_err(err)?;
			let args = args.map_or(Ok(Json::Null), |a| json::to_json(&a))?;
			let ticket = v.ticket.get() + 1;
			v.ticket.set(ticket);
			v.hear(c.as_ref());
			c.call(&v.caps.access(), &op, &args, Reply::new(ticket, &v.inbox));
			Ok(ticket)
		})?,
	)?;
	let v = views.clone();
	cap.raw_set(
		"subscribe",
		lua.create_function(move |_, target: Value| {
			let s = subject(&target)?;
			let rev = v
				.revision(&s)
				.ok_or_else(|| mlua::Error::runtime("unknown view or capability"))?;
			let mut subs = v.subs.borrow_mut();
			if !subs.iter().any(|(o, _)| *o == s) {
				if subs.len() >= MAX_OPEN {
					return Err(mlua::Error::runtime("too many subscriptions"));
				}
				match &s {
					Subject::Cap(name) => v.hear(v.caps.get(name).map_err(err)?.as_ref()),
					Subject::View(id) => {
						let name = v.open.borrow()[id].cap.clone();
						v.hear(v.caps.get(&name).map_err(err)?.as_ref());
					},
				}
				subs.push((s, rev));
			}
			Ok(rev)
		})?,
	)?;
	let v = views.clone();
	cap.raw_set(
		"unsubscribe",
		lua.create_function(move |_, target: Value| {
			let s = subject(&target)?;
			v.subs.borrow_mut().retain(|(o, _)| *o != s);
			Ok(())
		})?,
	)?;
	cap.set_readonly(true);
	api.raw_set("cap", cap)?;

	let v = views.clone();
	let list =
		move |key: String, h: Option<AnyUserData>, stride: u16, columns: u16| -> mlua::Result<()> {
			let Some(h) = h else {
				v.lists.borrow_mut().remove(&key);
				return Ok(());
			};
			let id = handle_id(&h)?;
			let view = v.view(id)?;
			if stride == 0 || columns > 256 || key.len() + 21 > 128 {
				return Err(mlua::Error::runtime("invalid virtual list"));
			}
			v.hear(v.caps.get(&v.open.borrow()[&id].cap).map_err(err)?.as_ref());
			let mut lists = v.lists.borrow_mut();
			if lists.len() >= MAX_OPEN && !lists.contains_key(&key) {
				return Err(mlua::Error::runtime("too many virtual lists"));
			}
			let l = lists.entry(key).or_insert_with(|| List {
				view: id,
				stride,
				columns,
				wanted: None,
				shown: Window::default(),
				seen: view.revision(),
				dirty: true,
			});
			if l.view != id || l.stride != stride || l.columns != columns {
				if (l.columns == 0) != (columns == 0) {
					return Err(mlua::Error::runtime("virtual list kind changed without remount"));
				}
				*l = List {
					view: id,
					stride,
					columns,
					wanted: l.wanted,
					shown: std::mem::take(&mut l.shown),
					seen: 0,
					dirty: true,
				};
			}
			Ok(())
		};
	let vlist = list.clone();
	api.raw_set(
		"vlist",
		lua.create_function(move |_, (k, h, stride): (String, Option<AnyUserData>, u16)| {
			vlist(k, h, stride, 0)
		})?,
	)?;
	api.raw_set(
		"vgrid",
		lua.create_function(
			move |_, (k, h, stride, cols): (String, Option<AnyUserData>, u16, u16)| {
				if cols == 0 {
					return Err(mlua::Error::runtime("vgrid needs at least one column"));
				}
				list(k, h, stride, cols)
			},
		)?,
	)?;
	let p = push.clone();
	let v = views.clone();
	api.raw_set(
		"reveal",
		lua.create_function(move |_, (k, index, block): (String, u32, Option<String>)| {
			if !v.is_list(&k) {
				return Err(mlua::Error::runtime("reveal needs a bound virtual list"));
			}
			let block = block.unwrap_or_default();
			p(k.len() + block.len(), UiOp::Reveal(k, index, block))
		})?,
	)?;
	let p = push.clone();
	api.raw_set(
		"icon",
		lua.create_function(move |_, (k, name): (String, String)| {
			if name.len() > 64 {
				return Err(mlua::Error::runtime("invalid icon name"));
			}
			p(k.len() + name.len(), UiOp::Icon(k, name))
		})?,
	)?;
	let p = push.clone();
	api.raw_set(
		"drag",
		lua.create_function(move |_, (k, payload, o): (String, String, Option<Table>)| {
			let mut spec = Dragging { payload, threshold: 4, axis: Axis::Both };
			if let Some(o) = opts(&o) {
				spec.threshold = o.get::<Option<u8>>("threshold")?.unwrap_or(4);
				spec.axis = match o.get::<Option<String>>("axis")?.as_deref() {
					None | Some("both") => Axis::Both,
					Some("x") => Axis::X,
					Some("y") => Axis::Y,
					Some(a) => return Err(mlua::Error::runtime(format!("unknown drag axis: {a}"))),
				};
			}
			p(k.len() + spec.payload.len(), UiOp::Drag(k, spec))
		})?,
	)?;
	let p = push.clone();
	api.raw_set(
		"swipe",
		lua.create_function(move |_, (k, o): (String, Option<Table>)| {
			let mut spec = Swiping { commit: 35, ..Swiping::default() };
			if let Some(o) = opts(&o) {
				const DIRS: [&str; 4] = ["left", "right", "up", "down"];
				for (i, d) in DIRS.iter().enumerate() {
					spec.actions[i] = o.get::<Option<String>>(*d)?.unwrap_or_default();
				}
				if let Some(r) = o.get::<Option<Table>>("reveal")? {
					for (i, d) in DIRS.iter().enumerate() {
						spec.reveal[i] = r.get::<Option<u16>>(*d)?.unwrap_or(0);
					}
				}
				if let Some(c) = o.get::<Option<f64>>("commit")? {
					spec.commit = (c.clamp(0.05, 0.95) * 100.0).round() as u8;
				}
				spec.close = o.get::<Option<bool>>("open")? == Some(false);
			}
			let cost = k.len() + spec.actions.iter().map(String::len).sum::<usize>();
			p(cost, UiOp::Swipe(k, spec))
		})?,
	)?;
	let p = push.clone();
	api.raw_set(
		"layer",
		lua.create_function(move |_, (k, tier, o): (String, String, Option<Table>)| {
			let mut spec = Layering { tier, ..Layering::default() };
			if let Some(o) = opts(&o) {
				spec.trap = o.get::<Option<String>>("trap")?.unwrap_or_default();
				spec.focus = o.get::<Option<String>>("focus")?.unwrap_or_default();
			}
			p(k.len() + spec.tier.len() + spec.trap.len() + spec.focus.len(), UiOp::Layer(k, spec))
		})?,
	)?;
	let p = push.clone();
	api.raw_set(
		"anchor",
		lua.create_function(move |_, (k, target, o): (String, String, Option<Table>)| {
			let mut spec =
				Anchoring { target, gap: 4, margin: 8, dismiss: true, ..Anchoring::default() };
			if let Some(o) = opts(&o) {
				spec.side = o.get::<Option<String>>("side")?.unwrap_or_default();
				spec.sizing = o.get::<Option<String>>("sizing")?.unwrap_or_default();
				spec.gap = o.get::<Option<i16>>("gap")?.unwrap_or(4);
				spec.margin = o.get::<Option<i16>>("margin")?.unwrap_or(8);
				spec.dismiss = o.get::<Option<bool>>("dismiss")?.unwrap_or(true);
				if let Some(t) = o.get::<Option<Table>>("point")? {
					spec.focal = Some([t.raw_get(1)?, t.raw_get(2)?, 0, 0]);
				}
				if let Some(t) = o.get::<Option<Table>>("rect")? {
					spec.focal = Some([t.raw_get(1)?, t.raw_get(2)?, t.raw_get(3)?, t.raw_get(4)?]);
				}
				if let Some(t) = o.get::<Option<Table>>("offset")? {
					spec.offset = [t.raw_get(1)?, t.raw_get(2)?];
				}
			}
			p(k.len() + spec.target.len() + 40, UiOp::Anchor(k, spec))
		})?,
	)?;
	let p = push.clone();
	api.raw_set(
		"canvas",
		lua.create_function(move |_, (k, items): (String, Table)| {
			let list = draw_list(items)?;
			p(k.len() + list.weight(), UiOp::Canvas(k, list))
		})?,
	)?;
	let p = push;
	api.raw_set(
		"slider",
		lua.create_function(move |_, (k, o): (String, Table)| {
			let steps: Vec<String> = o.get::<Vec<String>>("steps")?;
			if steps.len() > MAX_STEPS {
				return Err(mlua::Error::runtime(format!("a slider takes at most {MAX_STEPS} steps")));
			}
			let spec = SliderSpec {
				label: o.get::<Option<String>>("label")?.unwrap_or_default(),
				steps,
				value: o.get::<Option<u32>>("value")?.unwrap_or(0),
				disabled: o.get::<Option<bool>>("disabled")?.unwrap_or(false),
				values: o.get::<Option<Vec<String>>>("values")?.unwrap_or_default(),
			};
			spec.validate().map_err(err)?;
			p(k.len() + spec.weight(), UiOp::Slider(k, spec))
		})?,
	)?;
	Ok(())
}

#[cfg(test)]
mod tests {
	use std::cell::Cell;

	use serde_json::json;
	use stencil_ui::{Document, InputEvent, Modifiers, NodeId, Pointer, PointerButton};

	use super::{
		super::{Instance, Script},
		*,
	};
	use crate::replica::{
		Scene, Tree,
		cap::{Capability, Host, Signal},
	};

	/// A host dataset of `len` rows that counts what scripts pull from it.
	#[derive(Default)]
	struct Big {
		len:      Cell<usize>,
		revision: Cell<u64>,
		pulled:   Cell<usize>,
		read:     Cell<usize>,
		signal:   Signal,
	}
	struct Rows(Rc<Big>);
	impl View for Rows {
		fn revision(&self) -> u64 {
			self.0.read.set(self.0.read.get() + 1);
			self.0.revision.get()
		}

		fn len(&self) -> usize {
			self.0.len.get()
		}

		fn key(&self, index: usize) -> (u64, u64) {
			(index as u64, self.0.revision.get())
		}

		fn row(&self, index: usize) -> Json {
			self.0.pulled.set(self.0.pulled.get() + 1);
			json!({ "name": format!("row {index}") })
		}

		fn index_of(&self, key: u64) -> Option<usize> {
			usize::try_from(key).ok().filter(|&i| i < self.len())
		}
	}
	impl Capability for Rows {
		fn open(&self, _: &crate::replica::cap::Access, _: &Json) -> Result<Rc<dyn View>, String> {
			Ok(Rc::new(Rows(self.0.clone())))
		}

		fn revision(&self) -> u64 {
			self.0.revision.get()
		}

		fn signal(&self) -> &Signal {
			&self.0.signal
		}
	}

	const LIST: &str = r#"
return {
	mount = function(ui)
		ui.el("list", "", "div"); ui.classes("list", "list")
		ui.vlist("list", ui.cap.open("rows"), 20)
		ui.bind("list", "drop")
	end,
	row = function(ui, list, row, key, rec)
		ui.el(row .. "/name", row, "span"); ui.text(row .. "/name", rec.name)
		ui.bind(row, "click"); ui.drag(row, tostring(key), { threshold = 4, axis = "y" })
	end,
}"#;

	fn big(len: usize) -> (Rc<Big>, Caps) {
		let data = Rc::new(Big::default());
		data.len.set(len);
		let caps = Caps::default();
		caps.grant("rows", Rc::new(Rows(data.clone())));
		(data, caps)
	}

	fn window() -> Document {
		let mut doc = Document::new();
		doc.set_viewport(400.0, 300.0, 1.0);
		doc.add_sheet("test", ".list{height:200px;overflow:auto} .plugin-row{height:20px}");
		doc
	}

	/// Lay out, then deliver deferred window requests until the list settles.
	fn settle(doc: &mut Document, list: NodeId) {
		for _ in 0..4 {
			doc.rect(list);
			doc.update(0.0);
			doc.run_callbacks();
		}
	}

	fn rows(a: &Instance) -> usize {
		a.local
			.state
			.borrow()
			.tree
			.nodes
			.keys()
			.filter(|k| k.starts_with("list#") && !k.contains('/'))
			.count()
	}

	fn node(a: &Instance, key: &str) -> NodeId {
		a.local.state.borrow().tree.node(key).unwrap()
	}

	fn pointer(doc: &mut Document, down: Option<bool>, x: f32, y: f32) {
		let (pointer, mods, button) = (Pointer::MOUSE, Modifiers::default(), PointerButton::Primary);
		doc.handle_input(match down {
			Some(true) => InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods },
			Some(false) => InputEvent::PointerUp { x, y, button, pointer, mods },
			None => InputEvent::PointerMove { x, y, pointer, mods },
		});
	}

	#[test]
	fn a_100k_row_list_renders_and_pulls_only_the_window_around_its_viewport() {
		let mut doc = window();
		let (data, caps) = big(100_000);
		let body = doc.body();
		let host = Host { caps, ..Host::default() };
		let a = Instance::mount_with(LIST, &mut doc, body, Json::Null, host).unwrap();
		let list = node(&a, "list");
		settle(&mut doc, list);
		assert!(rows(&a) <= MAX_WINDOW && rows(&a) < 200, "{} rows mounted", rows(&a));
		assert!(data.pulled.get() < 200, "{} records pulled", data.pulled.get());
		doc.set_scroll(list, 0.0, 50_000.0 * 20.0);
		settle(&mut doc, list);
		let name = node(&a, "list#50002/name");
		assert_eq!(doc.text_content(name), "row 50002");
		assert!(rows(&a) < 200, "the window moved instead of growing: {}", rows(&a));
		assert!(data.pulled.get() < 400, "{} records pulled", data.pulled.get());
		assert!(a.local.state.borrow().tree.node("list#3").is_none(), "rows far above were retired");
	}

	#[test]
	fn rows_click_below_the_threshold_and_reorder_by_dataset_index_after_scrolling() {
		let mut doc = window();
		let (_, caps) = big(100_000);
		let body = doc.body();
		let a =
			Instance::mount_with(LIST, &mut doc, body, Json::Null, Host { caps, ..Host::default() })
				.unwrap();
		let heard = Rc::new(RefCell::new(Vec::new()));
		let sink = heard.clone();
		a.set_service_sink(Rc::new(move |ev: &crate::replica::UiEvent| {
			sink
				.borrow_mut()
				.push((ev.key.clone(), ev.name.clone(), ev.value.clone()));
		}));
		let list = node(&a, "list");
		doc.set_scroll(list, 0.0, 70_000.0 * 20.0);
		settle(&mut doc, list);
		let r = doc.rect(node(&a, "list#70002")).raw();
		let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
		// Two px of travel is still a click.
		pointer(&mut doc, Some(true), x, y);
		pointer(&mut doc, None, x, y + 2.0);
		pointer(&mut doc, Some(false), x, y + 2.0);
		assert_eq!(
			heard.borrow().last().map(|e| (e.0.as_str(), e.1.as_str())),
			Some(("list#70002", "click"))
		);
		heard.borrow_mut().clear();
		// Past it, the row drags and lands by dataset index, not window slot.
		pointer(&mut doc, Some(true), x, y);
		pointer(&mut doc, None, x, y + 6.0);
		assert!(doc.has_class(node(&a, "list#70002"), "dragging"));
		pointer(&mut doc, None, x, y + 64.0);
		pointer(&mut doc, Some(false), x, y + 64.0);
		let heard = heard.borrow();
		assert!(heard.iter().all(|e| e.1 != "click"), "a drag never clicks: {heard:?}");
		let drop = heard.iter().find(|e| e.1 == "drop").expect("drop");
		let parts: Vec<&str> = drop.2.split('\t').collect();
		assert_eq!(drop.0, "list");
		assert_eq!(parts[0], "70002");
		let index: usize = parts[1].parse().unwrap();
		assert!((70_004..=70_007).contains(&index), "dataset slot {index}");
		assert_eq!(parts[2], format!("list#{index}"));
	}

	/// Lanes side by side, each a draggable holding a zone for cards.
	const LANES: &str = r#"
return {
	mount = function(ui)
		ui.el("lanes", "", "div"); ui.classes("lanes", "lanes")
		ui.attr("lanes", "data-drop-accept", "L"); ui.bind("lanes", "drop")
		for i = 1, 3 do
			local l, c = "L" .. i, "c" .. i
			ui.el(l, "lanes", "div"); ui.classes(l, "lane"); ui.drag(l, l)
			ui.el(c, l, "div"); ui.classes(c, "cards")
			ui.attr(c, "data-drop-accept", "c"); ui.bind(c, "drop")
		end
	end,
}"#;

	#[test]
	fn a_drag_lands_only_in_a_zone_taking_its_payload_slotted_across_a_row() {
		let mut doc = Document::new();
		doc.set_viewport(400.0, 300.0, 1.0);
		doc.add_sheet(
			"test",
			".lanes{display:flex} .lane{flex:none;width:100px;height:200px} .cards{height:180px}",
		);
		let body = doc.body();
		let a = Instance::mount_with(LANES, &mut doc, body, Json::Null, Host::default()).unwrap();
		let heard = Rc::new(RefCell::new(Vec::new()));
		let sink = heard.clone();
		a.set_service_sink(Rc::new(move |ev: &crate::replica::UiEvent| {
			sink
				.borrow_mut()
				.push((ev.key.clone(), ev.name.clone(), ev.value.clone()));
		}));
		let first = doc.rect(node(&a, "L1")).raw();
		let last = doc.rect(node(&a, "L3")).raw();
		let (x, y) = (first.x + 10.0, first.y + first.h / 2.0);
		// Released over the last lane's card zone, right of its middle: the
		// lane goes to the lanes' end, not into the cards.
		let to = last.x + last.w * 0.75;
		pointer(&mut doc, Some(true), x, y);
		pointer(&mut doc, None, x + 8.0, y);
		assert!(doc.has_class(node(&a, "L1"), "dragging"));
		pointer(&mut doc, None, to, y);
		pointer(&mut doc, Some(false), to, y);
		let heard = heard.borrow();
		let drops: Vec<_> = heard.iter().filter(|e| e.1 == "drop").collect();
		assert_eq!(drops.len(), 1, "{heard:?}");
		assert_eq!((drops[0].0.as_str(), drops[0].2.as_str()), ("lanes", "L1\t2\t"));
	}

	#[test]
	fn views_are_scoped_to_granted_names_and_stop_hearing_after_unmount() {
		let mut doc = Document::new();
		let (data, caps) = big(10);
		let body = doc.body();
		let open = r#"return { mount = function(ui) ui.el("t","","p"); ui.text("t", tostring(ui.cap.open("rows"):len())); ui.cap.subscribe("rows") end,
			changed = function(ui, what, rev) ui.text("t", "rev " .. rev) end }"#;
		let unapproved = crate::replica::cap::Access::new("t", "main", 0, None, Vec::new());
		let scoped = Host { caps: caps.lease(unapproved), ..Host::default() };
		let denied = Instance::mount_with(open, &mut doc, body, Json::Null, scoped).unwrap();
		assert!(doc.text_content(denied.root()).contains("not granted"));
		let a =
			Instance::mount_with(open, &mut doc, body, Json::Null, Host { caps, ..Host::default() })
				.unwrap();
		assert_eq!(doc.text_content(node(&a, "t")), "10");
		data.revision.set(7);
		data.signal.publish(Some(&mut doc));
		assert_eq!(doc.text_content(node(&a, "t")), "rev 7");
		a.unmount(&mut doc).unwrap();
		let reads = data.read.get();
		data.revision.set(8);
		data.signal.publish(Some(&mut doc));
		assert_eq!(data.read.get(), reads, "an unmounted instance no longer reads its views");
	}

	#[test]
	fn a_revoked_lease_closes_the_views_it_opened() {
		let mut doc = Document::new();
		let (data, caps) = big(10);
		let body = doc.body();
		let open = r#"local h; return { mount = function(ui) ui.el("t","","p"); h = ui.cap.open("rows"); ui.text("t", tostring(h:len())); ui.cap.subscribe(h) end,
			changed = function(ui) local ok, e = pcall(function() return h:len() end); ui.text("t", ok and "open" or "closed") end }"#;
		let access = crate::replica::cap::Access::new("t", "main", 0, None, vec!["rows".into()]);
		let host = Host { caps: caps.lease(access.clone()), ..Host::default() };
		let a = Instance::mount_with(open, &mut doc, body, Json::Null, host).unwrap();
		assert_eq!(doc.text_content(node(&a, "t")), "10");
		access.revoke();
		let reads = data.read.get();
		data.revision.set(3);
		data.signal.publish(Some(&mut doc));
		assert_ne!(doc.text_content(node(&a, "t")), "open", "a revoked view is never read again");
		assert_eq!(data.read.get(), reads);
	}

	#[test]
	fn a_replay_image_carries_only_the_window_and_rebuilds_rows_before_their_children() {
		let (_, caps) = big(100_000);
		let vm = Script::with_caps(LIST, caps).unwrap();
		let ops = vm.model(true, &Json::Null).unwrap();
		let mut scene = Scene::default();
		scene.patch(&ops).unwrap();
		let image = scene.checkpoint();
		assert!(image.len() < 64 * 8, "{} ops", image.len());
		let at = |pred: &dyn Fn(&UiOp) -> bool| image.iter().position(|op| pred(op)).unwrap();
		assert!(
			at(&|op| matches!(op, UiOp::Rows(..)))
				< at(&|op| matches!(op, UiOp::El(k, ..) if k == "list#5/name"))
		);
		let mut doc = Document::new();
		let body = doc.body();
		let mut tree = Tree::mount(&mut doc, body);
		tree.apply(&mut doc, &image).unwrap();
		assert_eq!(doc.text_content(tree.node("list#5/name").unwrap()), "row 5");
		// A reconnect replays the same image onto the same nodes.
		let row = tree.node("list#5").unwrap();
		tree.apply(&mut doc, &image).unwrap();
		assert_eq!(tree.node("list#5"), Some(row));
	}

	const SWIPE: &str = r#"return { mount = function(ui)
		ui.el("card","","div"); ui.classes("card","card")
		ui.swipe("card", { left = "delete", right = "done", reveal = { left = 100 }, commit = 0.6 })
	end }"#;

	/// Mounts [`SWIPE`] under `parent`, recording its `swipe` events.
	fn swiping(doc: &mut Document, parent: NodeId) -> (Instance, Rc<RefCell<Vec<String>>>) {
		doc.add_sheet("card", ".card{width:300px;height:40px} .other{width:100px;height:30px}");
		let a = Instance::mount(SWIPE, doc, parent, Json::Null).unwrap();
		let heard = Rc::new(RefCell::new(Vec::new()));
		let sink = heard.clone();
		a.set_service_sink(Rc::new(move |ev: &crate::replica::UiEvent| {
			if &*ev.name == "swipe" {
				sink.borrow_mut().push(ev.value.to_string());
			}
		}));
		(a, heard)
	}

	/// Presses at `(x, y)`, moves `dx` in ten steps and releases.
	fn swipe(doc: &mut Document, x: f32, y: f32, dx: f32) {
		pointer(doc, Some(true), x, y);
		for step in 1..=10 {
			pointer(doc, None, x + dx * step as f32 / 10.0, y);
		}
		pointer(doc, Some(false), x + dx, y);
	}

	fn tap(doc: &mut Document, n: NodeId) {
		let r = doc.rect(n).raw();
		let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
		pointer(doc, Some(true), x, y);
		pointer(doc, Some(false), x, y);
	}

	#[test]
	fn a_swipe_claims_only_its_directions_rests_open_and_commits_without_per_move_events() {
		let mut doc = window();
		let body = doc.body();
		let (a, heard) = swiping(&mut doc, body);
		let card = node(&a, "card");
		assert_eq!(
			doc.attr(card, "data-gesture-drag")
				.and_then(|v| v.text())
				.as_deref(),
			Some("left right")
		);
		let r = doc.rect(card).raw();
		let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
		let swipe = |doc: &mut Document, dx: f32| swipe(doc, x, y, dx);
		swipe(&mut doc, -80.0);
		assert_eq!(*heard.borrow(), ["begin left", "open left"], "ten moves, two events");
		assert!(doc.has_class(card, "swipe-open"));
		// A tap on the open card closes it.
		pointer(&mut doc, Some(true), x, y);
		pointer(&mut doc, Some(false), x, y);
		assert_eq!(heard.borrow().last().map(String::as_str), Some("close left"));
		assert!(!doc.has_class(card, "swipe-open"));
		heard.borrow_mut().clear();
		swipe(&mut doc, 200.0);
		assert_eq!(*heard.borrow(), ["begin right", "commit right done"]);
		// A vertical drag is not claimed: no swipe at all.
		heard.borrow_mut().clear();
		pointer(&mut doc, Some(true), x, y);
		pointer(&mut doc, None, x, y + 30.0);
		pointer(&mut doc, Some(false), x, y + 30.0);
		assert!(heard.borrow().is_empty());
	}

	#[test]
	fn an_open_reveal_closes_on_a_press_in_another_pane_which_still_gets_its_click() {
		use stencil_ui::{EventKind, Tag};
		let mut doc = window();
		let body = doc.body();
		let pane = doc.create(Tag::Div);
		doc.append(body, pane);
		let (a, heard) = swiping(&mut doc, pane);
		// An interactive sibling in another pane, outside the plugin instance.
		let other = doc.create(Tag::Button);
		doc.add_class(other, "other");
		doc.append(body, other);
		let clicks = Rc::new(Cell::new(0));
		let count = clicks.clone();
		doc.on_event(other, EventKind::Click, move |_, _| count.set(count.get() + 1));
		let card = node(&a, "card");
		let r = doc.rect(card).raw();
		swipe(&mut doc, r.x + r.w / 2.0, r.y + r.h / 2.0, -80.0);
		assert!(doc.has_class(card, "swipe-open"));
		tap(&mut doc, other);
		assert_eq!(heard.borrow().last().map(String::as_str), Some("close left"));
		assert!(!doc.has_class(card, "swipe-open"));
		assert_eq!(clicks.get(), 1, "the press closed the reveal without being taken");
		// Closing ended the listener: later presses there run nothing of it.
		heard.borrow_mut().clear();
		tap(&mut doc, other);
		assert!(heard.borrow().is_empty());
		assert_eq!(clicks.get(), 2);
		// Unmounting while open cancels it too.
		swipe(&mut doc, r.x + r.w / 2.0, r.y + r.h / 2.0, -80.0);
		a.unmount(&mut doc).unwrap();
		heard.borrow_mut().clear();
		tap(&mut doc, other);
		assert!(heard.borrow().is_empty());
		assert_eq!(clicks.get(), 3);
	}

	#[test]
	fn a_modal_layer_takes_focus_inside_and_lets_go_when_removed() {
		let mut doc = Document::new();
		let body = doc.body();
		let a = Instance::mount(
			r#"return { mount = function(ui)
				ui.el("open","","button"); ui.bind("open","click")
			end, event = function(ui, ev)
				if ev.key == "open" then
					ui.el("sheet","","div"); ui.el("ok","sheet","button"); ui.text("ok","OK")
					ui.layer("sheet","modal",{ focus = "ok" }); ui.anchor("sheet","open",{ side = "above", gap = 6 })
				else ui.remove("sheet") end
			end }"#,
			&mut doc,
			body,
			Json::Null,
		)
		.unwrap();
		let opener = node(&a, "open");
		doc.focus(opener);
		a.event(&mut doc, &crate::replica::UiEvent::named("open", "click", ""))
			.unwrap();
		let ok = node(&a, "ok");
		assert_eq!(doc.focused(), Some(ok));
		a.event(&mut doc, &crate::replica::UiEvent::named("ok", "click", ""))
			.unwrap();
		assert!(!doc.contains(ok));
		assert_ne!(doc.focused(), Some(ok));
	}
}
