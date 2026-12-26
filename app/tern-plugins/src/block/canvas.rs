//! Native, persisted `tern.canvas` blocks and their pane-input transport.
//!
//! Updates are atomic and owner-only. Paste and ordinary keys never update a
//! canvas; window callers validate the same [`Change`] before sending it.

use serde_json::{Map, Value, json};
use stencil_term::surface::Kind;
use tern_sdk::reconcile::{Doc, Tree};

#[cfg(hosts)]
use super::{
	SURFACE,
	input::{Decoder, Input},
};
#[cfg(hosts)]
use crate::host::{Out, Shared};

/// Largest encoded update body, in bytes.
pub const CHANGE_MAX: usize = 256 << 10;
/// Most supplied nodes across the view and dock.
pub const NODES_MAX: usize = 2_000;
/// Deepest supplied node, counting the supplied root as one.
pub const DEPTH_MAX: usize = 32;

/// A canvas's durable state; an empty owner is only used before its first
/// update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Canvas {
	/// Plugin id or `carly`, fixed by the first update.
	pub owner: String,
	/// Pane title, at most 80 characters.
	pub title: String,
	/// Action context, at most 2,000 characters.
	pub about: String,
	/// Drawn content root.
	pub view:  Option<Value>,
	/// Drawn bottom-bar root.
	pub dock:  Option<Value>,
}

impl Default for Canvas {
	fn default() -> Self {
		Self {
			owner: String::new(),
			title: "Canvas".into(),
			about: String::new(),
			view:  None,
			dock:  None,
		}
	}
}

/// One update; `Some(null)` clears a root, and a keyed `None` removes a child.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
	/// Identity of the sender, checked against the persisted owner.
	pub owner: String,
	/// Replacement title.
	pub title: Option<String>,
	/// Replacement action context.
	pub about: Option<String>,
	/// Replacement content root.
	pub view:  Option<Value>,
	/// Replacement dock root.
	pub dock:  Option<Value>,
	/// Relative content paths and their replacements, applied in order.
	pub set:   Vec<(String, Option<Value>)>,
}

impl Change {
	/// Decodes a window update, normalizing `md` to a Markdown node.
	///
	/// # Errors
	/// Malformed fields, ambiguous `md` plus `view`, or a limit violation.
	pub fn from_value(value: &Value) -> Result<Self, String> {
		if value.to_string().len() > CHANGE_MAX {
			return Err(stencil_i18n::tr!("canvas.change_size").into_owned());
		}
		let obj = value
			.as_object()
			.ok_or_else(|| stencil_i18n::tr!("canvas.change_table").into_owned())?;
		let text = |key: &str| -> Result<Option<String>, String> {
			match obj.get(key) {
				None | Some(Value::Null) => Ok(None),
				Some(Value::String(s)) => Ok(Some(s.clone())),
				Some(_) => Err(stencil_i18n::tr!("canvas.string_field", key = key)),
			}
		};
		let mut change = Self {
			owner: text("owner")?
				.ok_or_else(|| stencil_i18n::tr!("canvas.missing_owner").into_owned())?,
			title: text("title")?,
			about: text("about")?,
			view:  obj.get("view").cloned(),
			dock:  obj.get("dock").cloned(),
			set:   Vec::new(),
		};
		if let Some(md) = text("md")? {
			if change.view.is_some() {
				return Err(stencil_i18n::tr!("canvas.change_md_and_view").into_owned());
			}
			change.view = Some(json!({"k": "md", "p": {"text": md}}));
		}
		if let Some(set) = obj.get("set").filter(|v| !v.is_null()) {
			let set = set
				.as_object()
				.ok_or_else(|| stencil_i18n::tr!("canvas.set_table").into_owned())?;
			for (path, node) in set {
				let node = if *node == Value::Bool(false) {
					None
				} else {
					Some(node.clone())
				};
				change.set.push((path.clone(), node));
			}
		}
		check(&change)?;
		Ok(change)
	}

	/// The canonical transport body, with Markdown already normalized.
	#[must_use]
	pub fn value(&self) -> Value {
		let mut obj = Map::new();
		obj.insert("owner".into(), self.owner.clone().into());
		for (key, value) in [("title", &self.title), ("about", &self.about)] {
			if let Some(value) = value {
				obj.insert(key.into(), value.clone().into());
			}
		}
		for (key, value) in [("view", &self.view), ("dock", &self.dock)] {
			if let Some(value) = value {
				obj.insert(key.into(), value.clone());
			}
		}
		if !self.set.is_empty() {
			obj.insert(
				"set".into(),
				Value::Object(
					self
						.set
						.iter()
						.map(|(path, node)| (path.clone(), node.clone().unwrap_or(Value::Bool(false))))
						.collect(),
				),
			);
		}
		Value::Object(obj)
	}
}

impl Canvas {
	/// Restores version-one saved state, rechecking the native limits.
	///
	/// # Errors
	/// Unsupported version, missing metadata, or an invalid tree.
	pub fn from_state(state: &Value) -> Result<Self, String> {
		Self::restore(state).map(|(canvas, _)| canvas)
	}

	fn restore(state: &Value) -> Result<(Self, Doc), String> {
		if state.get("v") != Some(&json!(1)) {
			return Err(stencil_i18n::tr!("canvas.state_version").into_owned());
		}
		let string = |key: &str| {
			state
				.get(key)
				.and_then(Value::as_str)
				.map(str::to_owned)
				.ok_or_else(|| stencil_i18n::tr!("canvas.state_field", key = key))
		};
		let canvas = Self {
			owner: string("owner")?,
			title: string("title")?,
			about: string("about")?,
			view:  state.get("view").filter(|v| !v.is_null()).cloned(),
			dock:  state.get("dock").filter(|v| !v.is_null()).cloned(),
		};
		let view = canvas.validate()?;
		Ok((canvas, view))
	}

	/// Version-one state stored alongside the pane's launch.
	#[must_use]
	pub fn state(&self) -> Value {
		json!({"v": 1, "owner": self.owner, "title": self.title, "about": self.about,
			"view": self.view, "dock": self.dock})
	}

	/// Applies a whole replacement and keyed edits without partial changes.
	/// Paths address children of `view` by `p.key` or their current index,
	/// each within its parent: moving a node to another parent removes it
	/// and adds it there (its `motionKey` keeps its look across the move).
	///
	/// # Errors
	/// Owner mismatch, malformed paths/trees, missing parents, or limits.
	pub fn apply(&mut self, change: Change) -> Result<(), String> {
		check(&change)?;
		self.apply_checked(change).map(|_| ())
	}

	// The decoded change has already passed check; keep the reconciled view for
	// the link.
	fn apply_checked(&mut self, change: Change) -> Result<Doc, String> {
		if !self.owner.is_empty() && self.owner != change.owner {
			return Err(stencil_i18n::tr!("canvas.owner_mismatch").into_owned());
		}
		let mut next = self.clone();
		next.owner = change.owner;
		if let Some(title) = change.title {
			next.title = title;
		}
		if let Some(about) = change.about {
			next.about = about;
		}
		if let Some(view) = change.view {
			next.view = (!view.is_null()).then_some(view);
		}
		if let Some(dock) = change.dock {
			next.dock = (!dock.is_null()).then_some(dock);
		}
		for (path, node) in change.set {
			let root = next
				.view
				.as_mut()
				.ok_or_else(|| stencil_i18n::tr!("canvas.missing_view"))?;
			set(root, &path, node)?;
		}
		let view = next.validate()?;
		*self = next;
		Ok(view)
	}

	/// Region roots wrap supplied content so its root is drawn too.
	/// `main.__canvas` contains replica-readable metadata as hidden text.
	#[must_use]
	pub fn tree(&self) -> Value {
		let metadata = json!({"v": 1, "owner": self.owner,
			"title": self.title, "about": self.about});
		let mut children = vec![json!({"k": "text", "p": {
			"key": "__canvas", "hidden": true, "text": metadata.to_string(),
		}})];
		children.extend(self.view.iter().cloned());
		let mut tree = json!({"main": {"k": "col", "c": children}});
		if let Some(dock) = &self.dock {
			tree["dock"] = json!({"k": "col", "c": [dock]});
		}
		tree
	}

	/// The primary text (`p.text`) of the node that surface events name by
	/// wire id `id` (`main.1.retry`) in the [tree](Self::tree) this canvas
	/// draws; `None` without such a node or text.
	#[must_use]
	pub fn node_text(&self, id: &str) -> Option<String> {
		// A child's id is its parent's, a dot and its key or index.
		fn find<'a>(node: &'a Tree, id: &str) -> Option<&'a Tree> {
			let rest = id.strip_prefix(node.id())?;
			if rest.is_empty() {
				return Some(node);
			}
			rest
				.starts_with('.')
				.then(|| node.children().iter().find_map(|child| find(child, id)))
				.flatten()
		}
		let doc = Doc::from_json(&self.tree()).ok()?;
		let node = doc
			.regions()
			.iter()
			.flatten()
			.find_map(|root| find(root, id))?;
		node.props().get("text")?.as_str().map(str::to_owned)
	}

	/// The update keeping `sizes`, the shares a surface `change` event says
	/// the user dragged split `id` to (a wire id of the [tree](Self::tree)
	/// this canvas draws, as for [`Self::node_text`]), as that split's
	/// `sizes`: the canvas draws them again whenever it is drawn anew, and
	/// its owner reads them back. `None` when `id` names no `split` here, or
	/// `sizes` is not a list of numbers.
	#[must_use]
	pub fn resize(&self, id: &str, sizes: &Value) -> Option<Change> {
		if !sizes
			.as_array()
			.is_some_and(|shares| shares.iter().all(Value::is_number))
		{
			return None;
		}
		let (mut view, mut dock) = (self.view.clone(), self.dock.clone());
		let main = view.as_mut().and_then(|root| {
			let at = format!("main.{}", child_key(root, 1));
			node_at(root, &at, id)
		});
		let (node, docked) = if let Some(node) = main {
			(node, false)
		} else {
			let root = dock.as_mut()?;
			let at = format!("dock.{}", child_key(root, 0));
			(node_at(root, &at, id)?, true)
		};
		if node.get("k").and_then(Value::as_str) != Some("split") {
			return None;
		}
		let props = node
			.as_object_mut()?
			.entry("p")
			.or_insert_with(|| json!({}));
		if props.is_null() {
			*props = json!({});
		}
		props.as_object_mut()?.insert("sizes".into(), sizes.clone());
		Some(Change {
			owner: self.owner.clone(),
			view: if docked { None } else { view },
			dock: if docked { dock } else { None },
			..Change::default()
		})
	}

	fn validate(&self) -> Result<Doc, String> {
		owner(&self.owner)?;
		text_limits(Some(&self.title), Some(&self.about))?;
		if self
			.view
			.as_ref()
			.and_then(|n| n.get("p"))
			.and_then(|p| p.get("key"))
			.and_then(Value::as_str)
			== Some("__canvas")
		{
			return Err(stencil_i18n::tr!("canvas.root_key").into_owned());
		}
		let mut count = 0;
		for root in self.view.iter().chain(&self.dock) {
			nodes(root, 1, &mut count)?;
		}
		Doc::from_json(&self.tree()).map_err(|e| e.to_string())
	}
}

/// Checks update limits, kind vocabulary and sibling identities.
///
/// # Errors
/// Invalid owner, text, node, path, or an encoded body over 256 KiB.
pub fn check(change: &Change) -> Result<(), String> {
	owner(&change.owner)?;
	text_limits(change.title.as_deref(), change.about.as_deref())?;
	if change.value().to_string().len() > CHANGE_MAX {
		return Err(stencil_i18n::tr!("canvas.change_size").into_owned());
	}
	let mut count = 0;
	for node in change
		.view
		.iter()
		.chain(&change.dock)
		.chain(change.set.iter().filter_map(|(_, node)| node.as_ref()))
	{
		if !node.is_null() {
			nodes(node, 1, &mut count)?;
			Doc::from_json(&json!({"main": node})).map_err(|e| e.to_string())?;
		}
	}
	if change
		.view
		.as_ref()
		.and_then(|n| n.get("p"))
		.and_then(|p| p.get("key"))
		.and_then(Value::as_str)
		== Some("__canvas")
	{
		return Err(stencil_i18n::tr!("canvas.root_key").into_owned());
	}
	for (path, node) in &change.set {
		if path.is_empty() || path.split('.').any(str::is_empty) {
			return Err(stencil_i18n::tr!("canvas.invalid_path", path = format!("{path:?}")));
		}
		if node.as_ref().is_some_and(Value::is_null) {
			return Err(stencil_i18n::tr!("canvas.set_null").into_owned());
		}
	}
	Ok(())
}

/// Encodes an update on the ordered pane-input channel. Call [`check`] first.
#[must_use]
pub fn envelope(change: &Change) -> Vec<u8> {
	let json = change.value().to_string();
	let mut wire = Vec::with_capacity(json.len() + 16);
	wire.extend_from_slice(b"\x1b_tern-canvas;");
	wire.extend_from_slice(json.as_bytes());
	wire.extend_from_slice(b"\x1b\\");
	wire
}

fn owner(owner: &str) -> Result<(), String> {
	let mut bytes = owner.bytes();
	if owner.len() > 32
		|| !bytes.next().is_some_and(|b| b.is_ascii_lowercase())
		|| !bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
	{
		return Err(stencil_i18n::tr!("canvas.owner_id").into_owned());
	}
	Ok(())
}

fn text_limits(title: Option<&str>, about: Option<&str>) -> Result<(), String> {
	if title.is_some_and(|s| s.chars().count() > 80) {
		return Err(stencil_i18n::tr!("canvas.title_limit").into_owned());
	}
	if about.is_some_and(|s| s.chars().count() > 2_000) {
		return Err(stencil_i18n::tr!("canvas.about_limit").into_owned());
	}
	Ok(())
}

fn nodes(node: &Value, depth: usize, count: &mut usize) -> Result<(), String> {
	*count += 1;
	if *count > NODES_MAX {
		return Err(stencil_i18n::tr!("canvas.node_limit").into_owned());
	}
	if depth > DEPTH_MAX {
		return Err(stencil_i18n::tr!("canvas.depth_limit").into_owned());
	}
	let kind = node
		.get("k")
		.and_then(Value::as_str)
		.ok_or_else(|| stencil_i18n::tr!("canvas.missing_kind").into_owned())?;
	match Kind::parse(kind) {
		None => return Err(stencil_i18n::tr!("canvas.unknown_kind", kind = format!("{kind:?}"))),
		Some(Kind::Editor | Kind::Input | Kind::Image | Kind::Media | Kind::Web) => {
			return Err(stencil_i18n::tr!("canvas.unsupported_kind", kind = format!("{kind:?}")));
		},
		Some(_) => {},
	}
	if let Some(children) = node.get("c").and_then(Value::as_array) {
		for child in children {
			nodes(child, depth + 1, count)?;
		}
	}
	Ok(())
}

/// The node at wire id `id` in `node`, itself at wire id `at`: a child's id
/// is its parent's, a dot and its key or index.
fn node_at<'a>(node: &'a mut Value, at: &str, id: &str) -> Option<&'a mut Value> {
	if at == id {
		return Some(node);
	}
	if !id
		.strip_prefix(at)
		.is_some_and(|rest| rest.starts_with('.'))
	{
		return None;
	}
	node
		.get_mut("c")?
		.as_array_mut()?
		.iter_mut()
		.enumerate()
		.find_map(|(i, child)| {
			let child_at = format!("{at}.{}", child_key(child, i));
			node_at(child, &child_at, id)
		})
}

fn child_key(node: &Value, index: usize) -> String {
	match node.get("p").and_then(|p| p.get("key")) {
		Some(Value::String(s)) => s.clone(),
		Some(Value::Number(n)) => n.to_string(),
		_ => index.to_string(),
	}
}

fn set(root: &mut Value, path: &str, node: Option<Value>) -> Result<(), String> {
	let mut parts = path.split('.').peekable();
	let mut parent = root;
	while let Some(key) = parts.next() {
		let obj = parent
			.as_object_mut()
			.ok_or_else(|| stencil_i18n::tr!("canvas.parent_node").into_owned())?;
		if parts.peek().is_none() {
			let children = obj.entry("c").or_insert_with(|| json!([]));
			if children.is_null() || children.as_object().is_some_and(Map::is_empty) {
				*children = json!([]);
			}
			let children = children
				.as_array_mut()
				.ok_or_else(|| stencil_i18n::tr!("canvas.children_list").into_owned())?;
			let index = children
				.iter()
				.enumerate()
				.position(|(i, c)| child_key(c, i) == key);
			match (index, node) {
				(Some(i), Some(node)) => children[i] = keyed(node, key)?,
				(Some(i), None) => {
					children.remove(i);
				},
				(None, Some(node)) => children.push(keyed(node, key)?),
				(None, None) => {
					return Err(stencil_i18n::tr!("canvas.unknown_path", path = format!("{path:?}")));
				},
			}
			return Ok(());
		}
		let children = obj
			.get_mut("c")
			.and_then(Value::as_array_mut)
			.ok_or_else(|| stencil_i18n::tr!("canvas.unknown_parent", path = format!("{path:?}")))?;
		let index = children
			.iter()
			.enumerate()
			.position(|(i, c)| child_key(c, i) == key)
			.ok_or_else(|| stencil_i18n::tr!("canvas.unknown_parent", path = format!("{path:?}")))?;
		parent = &mut children[index];
	}
	Err(stencil_i18n::tr!("canvas.empty_path").into_owned())
}

fn keyed(mut node: Value, key: &str) -> Result<Value, String> {
	let obj = node
		.as_object_mut()
		.ok_or_else(|| stencil_i18n::tr!("canvas.replacement_node"))?;
	let props = obj.entry("p").or_insert_with(|| json!({}));
	if props.is_null() {
		*props = json!({});
	}
	let props = props
		.as_object_mut()
		.ok_or_else(|| stencil_i18n::tr!("canvas.props_table"))?;
	props.insert("key".into(), key.into());
	Ok(node)
}

/// A native canvas pane's link; it has no Lua worker and survives plugin
/// reloads.
#[cfg(hosts)]
pub struct CanvasLink {
	pane:    u64,
	canvas:  Canvas,
	view:    Doc,
	seq:     u64,
	decoder: Decoder,
	shared:  Shared,
}

/// What a canvas titled `title` sends when it starts ([`super::start`]): it
/// declares no features, mode, chat or font.
#[cfg(hosts)]
fn start(title: &str) -> Vec<u8> {
	let options = super::Options::default();
	super::start(&super::Start { plugin: "tern", block: "canvas", title, options: &options })
}

#[cfg(hosts)]
impl CanvasLink {
	pub(crate) fn new(pane: u64, saved: Option<&str>, shared: Shared) -> Result<Self, String> {
		let (canvas, view) = if let Some(saved) = saved {
			Canvas::restore(&serde_json::from_str::<Value>(saved).map_err(|e| e.to_string())?)?
		} else {
			let canvas = Canvas::default();
			let view = Doc::from_json(&canvas.tree()).map_err(|e| e.to_string())?;
			(canvas, view)
		};
		let mut bytes = start(&canvas.title);
		super::title(&mut bytes, &canvas.title);
		let frame = super::frame(1, Doc::default().ops(&view, SURFACE));
		shared.push(vec![Out::PaneBytes { pane, bytes }, Out::SurfaceFrame { pane, frame }]);
		Ok(Self { pane, canvas, view, seq: 1, decoder: Decoder::default(), shared })
	}
}

#[cfg(hosts)]
impl std::fmt::Debug for CanvasLink {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("CanvasLink")
			.field("pane", &self.pane)
			.field("canvas", &self.canvas)
			.finish_non_exhaustive()
	}
}

#[cfg(hosts)]
impl stencil_term::Link for CanvasLink {
	fn write(&mut self, bytes: &[u8]) {
		for input in self.decoder.feed(bytes) {
			let Input::Canvas(value) = input else {
				continue;
			};
			let result = Change::from_value(&value).and_then(|change| {
				let title_changed = change
					.title
					.as_ref()
					.is_some_and(|title| *title != self.canvas.title);
				self
					.canvas
					.apply_checked(change)
					.map(|next| (next, title_changed))
			});
			let (next, title_changed) = match result {
				Ok(result) => result,
				Err(error) => {
					tracing::debug!(pane = self.pane, %error, "rejected canvas update");
					continue;
				},
			};
			self.seq += 1;
			let pane = self.pane;
			let frame = super::frame(self.seq, self.view.ops(&next, SURFACE));
			let mut outs = Vec::with_capacity(if title_changed { 3 } else { 2 });
			outs.push(Out::SurfaceFrame { pane, frame });
			if title_changed {
				let mut bytes = Vec::new();
				super::title(&mut bytes, &self.canvas.title);
				outs.push(Out::PaneBytes { pane, bytes });
			}
			self.view = next;
			outs.push(Out::PaneState { pane, state: self.canvas.state().to_string() });
			self.shared.push(outs);
		}
	}

	// Paste is a distinct transport operation and must never impersonate an
	// envelope.
	fn paste(&mut self, _text: &str, _flavors: Vec<(String, Vec<u8>)>) {}

	fn exit_status(&mut self) -> Option<i32> {
		None
	}

	fn clear(&mut self) {
		self
			.shared
			.push(vec![Out::PaneBytes { pane: self.pane, bytes: super::CLEAR.to_vec() }]);
	}
}

#[cfg(hosts)]
impl Drop for CanvasLink {
	fn drop(&mut self) {
		let mut bytes = Vec::new();
		super::close(&mut bytes, None, false);
		self
			.shared
			.push(vec![Out::PaneBytes { pane: self.pane, bytes }]);
	}
}

#[cfg(test)]
mod tests {
	use stencil_thread::Wake;

	use super::*;
	use crate::{
		catalog::CANVAS,
		host::{BlockLaunch, Runtime},
		manifest::{Paths, Switches},
	};

	fn change(value: Value) -> Change {
		let mut value = value;
		value["owner"] = json!("hello");
		Change::from_value(&value).unwrap()
	}

	fn text(key: &str, value: &str) -> Value {
		json!({"k": "text", "p": {"key": key, "text": value}})
	}

	fn runtime(tmp: &tempfile::TempDir) -> Runtime {
		Runtime::load(
			Paths { plugins: tmp.path().join("empty-plugins"), data: tmp.path().join("data") },
			Switches::default(),
			Wake::Noop,
			crate::clock::Clock::default(),
		)
	}

	fn opening(pane: u64, canvas: &Canvas) -> [Out; 2] {
		let mut bytes = super::start(&canvas.title);
		super::super::title(&mut bytes, &canvas.title);
		let view = Doc::from_json(&canvas.tree()).unwrap();
		let frame = super::super::frame(1, Doc::default().ops(&view, SURFACE));
		[Out::PaneBytes { pane, bytes }, Out::SurfaceFrame { pane, frame }]
	}

	fn screen() -> stencil_term::Screen {
		stencil_term::Screen::with_config(80, 24, stencil_term::Config {
			surfaces: true,
			..Default::default()
		})
	}

	fn saved(outs: &[Out]) -> String {
		outs
			.iter()
			.rev()
			.find_map(|out| match out {
				Out::PaneState { state, .. } => Some(state.clone()),
				_ => None,
			})
			.expect("saved canvas state")
	}

	#[test]
	fn replace_keyed_append_remove_and_atomic_errors() {
		let mut canvas = Canvas::default();
		canvas
			.apply(change(json!({
				"title": "CI", "about": "Retry a job",
				"view": {"k": "col", "c": [
					{"k": "row", "p": {"key": "jobs"}, "c": [text("build", "failing")]},
				]},
			})))
			.unwrap();
		canvas
			.apply(change(json!({"set": {
				"jobs.build": text("ignored-key", "passing"),
				"jobs.test": text("test", "running"),
			}})))
			.unwrap();
		assert_eq!(canvas.view.as_ref().unwrap()["c"][0]["c"][0], text("build", "passing"));
		assert_eq!(canvas.view.as_ref().unwrap()["c"][0]["c"][1], text("test", "running"));
		canvas
			.apply(change(json!({"set": {"jobs.build": false}})))
			.unwrap();
		assert_eq!(canvas.view.as_ref().unwrap()["c"][0]["c"], json!([text("test", "running")]));
		let before = canvas.clone();
		let invalid = change(json!({"title": "Do not commit", "set": {
			"jobs.test": text("test", "changed"), "missing.child": text("child", "bad"),
		}}));
		assert!(canvas.apply(invalid).unwrap_err().contains("parent"));
		assert_eq!(canvas, before);
		canvas
			.apply(change(json!({"md": "# Ready", "dock": text("bar", "Actions")})))
			.unwrap();
		assert_eq!(canvas.view.as_ref().unwrap()["k"], "md");
		assert_eq!(canvas.tree()["dock"]["c"][0], text("bar", "Actions"));
		canvas
			.apply(change(json!({"view": null, "dock": null})))
			.unwrap();
		assert!(canvas.view.is_none() && canvas.dock.is_none());
	}

	#[test]
	fn a_card_moved_to_another_parent_changes_id_and_keeps_its_motion_key() {
		fn ids_of(node: &Tree, key: &str, out: &mut Vec<String>) {
			if node.props().get("motionKey").and_then(Value::as_str) == Some(key) {
				out.push(node.id().to_owned());
			}
			for child in node.children() {
				ids_of(child, key, out);
			}
		}
		let ids = |canvas: &Canvas| {
			let doc = Doc::from_json(&canvas.tree()).unwrap();
			let mut out = Vec::new();
			for root in doc.regions().iter().flatten() {
				ids_of(root, "c7", &mut out);
			}
			out
		};
		let card = json!({"k": "card", "p": {"key": "c7", "motionKey": "c7", "head": "Deploy"}});
		let working = json!({"k": "section", "p": {"key": "working", "motionKey": "working"},
			"c": [card]});
		let mut canvas = Canvas::default();
		canvas
			.apply(change(json!({"view": {"k": "col", "p": {"transition": "layout"}, "c": [
				{"k": "section", "p": {"key": "attention", "motionKey": "attention"}},
				working,
			]}})))
			.unwrap();
		assert_eq!(ids(&canvas), ["main.1.working.c7"]);
		canvas
			.apply(change(json!({"set": {"working.c7": false, "attention.c7": card}})))
			.unwrap();
		assert_eq!(ids(&canvas), ["main.1.attention.c7"]);
		assert_eq!(canvas.view.as_ref().unwrap()["p"]["transition"], "layout");
	}

	#[test]
	fn node_text_reads_the_node_a_surface_event_names() {
		let mut canvas = Canvas::default();
		canvas
			.apply(change(json!({
				"view": {"k": "col", "c": [
					text("status", "failing"),
					{"k": "badge", "p": {"key": "retry", "text": "Retry"}},
					{"k": "text", "p": {"text": "unkeyed"}},
				]},
				"dock": text("bar", "Actions"),
			})))
			.unwrap();
		assert_eq!(canvas.node_text("main.1.retry").as_deref(), Some("Retry"));
		assert_eq!(canvas.node_text("main.1.2").as_deref(), Some("unkeyed"));
		assert_eq!(canvas.node_text("dock.bar").as_deref(), Some("Actions"));
		assert_eq!(canvas.node_text("main.1"), None, "a column has no text");
		assert_eq!(canvas.node_text("main.10"), None);
		assert_eq!(canvas.node_text("retry"), None);
	}

	#[test]
	fn a_dragged_split_keeps_its_shares_as_sizes_in_the_view_or_the_dock() {
		let split = |key: &str, a: Value, b: Value| json!({"k": "split", "p": {"key": key, "dir": "col", "sizes": [0.4, 0.6]}, "c": [a, b]});
		let inner = split("inner", text("a", "A"), text("b", "B"));
		let mut canvas = Canvas::default();
		canvas
			.apply(change(json!({
				"view": split("regions", text("top", "Tasks"), inner),
				"dock": {"k": "row", "c": [split("bar", text("l", "L"), text("r", "R"))]},
			})))
			.unwrap();
		let dock = canvas.dock.clone();
		let resized = canvas
			.resize("main.regions", &json!([0.7, 0.3]))
			.expect("the root split");
		assert_eq!(resized.dock, None, "the dock stays as it is");
		canvas.apply(resized).unwrap();
		assert_eq!(canvas.view.as_ref().unwrap()["p"]["sizes"], json!([0.7, 0.3]));
		assert_eq!(canvas.view.as_ref().unwrap()["p"]["key"], "regions");
		let resized = canvas
			.resize("main.regions.inner", &json!([0.25, 0.75]))
			.expect("a nested split");
		canvas.apply(resized).unwrap();
		let view = canvas.view.as_ref().unwrap();
		assert_eq!(
			(&view["p"]["sizes"], &view["c"][1]["p"]["sizes"]),
			(&json!([0.7, 0.3]), &json!([0.25, 0.75]))
		);
		assert_eq!(canvas.dock, dock);
		let resized = canvas
			.resize("dock.0.bar", &json!([0.5, 0.5]))
			.expect("a split in the dock");
		assert_eq!(resized.view, None, "the view stays as it is");
		canvas.apply(resized).unwrap();
		assert_eq!(canvas.dock.as_ref().unwrap()["c"][0]["p"]["sizes"], json!([0.5, 0.5]));
		assert!(
			canvas
				.resize("main.regions.top", &json!([0.5, 0.5]))
				.is_none(),
			"not a split"
		);
		assert!(canvas.resize("main.region", &json!([0.5, 0.5])).is_none(), "no such node");
		assert!(canvas.resize("main.regions", &json!("wide")).is_none(), "not shares");
	}

	#[test]
	fn limits_and_vocabulary_are_checked_before_commit() {
		let mut canvas = Canvas::default();
		canvas
			.apply(change(json!({"title": "界".repeat(80), "about": "界".repeat(2000)})))
			.unwrap();
		for bad in [
			json!({"title": "x".repeat(81)}),
			json!({"about": "x".repeat(2001)}),
			json!({"view": {"k": "unknown"}}),
			json!({"view": {"k": "editor"}}),
			json!({"view": {"k": "input"}}),
			json!({"view": {"k": "image"}}),
			json!({"view": text("__canvas", "collision")}),
			json!({"view": {"k": "row", "c": [text("same", "a"), text("same", "b")]}}),
			json!({"set": {"bad..path": false}}),
			json!({"view": {"k": "md", "p": {"text": "x".repeat(CHANGE_MAX)}}}),
		] {
			let mut bad = bad;
			bad["owner"] = json!("hello");
			assert!(Change::from_value(&bad).is_err(), "{bad}");
		}
		let mut deep = json!({"k": "text"});
		for _ in 1..DEPTH_MAX {
			deep = json!({"k": "col", "c": [deep]});
		}
		canvas.apply(change(json!({"view": deep}))).unwrap();
		let too_deep = json!({"k": "col", "c": [canvas.view.clone().unwrap()]});
		assert!(
			check(&Change { owner: "hello".into(), view: Some(too_deep), ..Change::default() })
				.unwrap_err()
				.contains("depth")
		);

		let many = json!({"k": "col", "c": vec![json!({"k": "text"}); NODES_MAX - 1]});
		canvas.apply(change(json!({"view": many}))).unwrap();
		let before = canvas.clone();
		// Each change alone is small; total persisted nodes must still stay
		// capped.
		assert!(
			canvas
				.apply(change(json!({"set": {"extra": text("extra", "overflow")}})))
				.unwrap_err()
				.contains("2000")
		);
		assert_eq!(canvas, before);
		assert!(Canvas::from_state(&json!({"v": 2})).is_err());
	}

	#[test]
	fn envelope_decodes_split_body_and_terminator() {
		let change = change(json!({"md": "Unicode: 界", "title": "CI"}));
		let wire = envelope(&change);
		for split in 2..wire.len() {
			let mut decoder = Decoder::default();
			assert!(decoder.feed(&wire[..split]).is_empty(), "split {split}");
			assert_eq!(decoder.feed(&wire[split..]), [Input::Canvas(change.value())]);
		}
		let mut decoder = Decoder::default();
		assert!(decoder.feed(b"\x1b_tern-canvas;not-json\x1b\\").is_empty());
		assert!(decoder.feed(b"\x1b_tern-canvas;[]\x1b\\").is_empty());
		let oversized =
			format!("\x1b_tern-canvas;{{\"owner\":\"{}\"}}\x1b\\", "x".repeat(CHANGE_MAX));
		assert!(decoder.feed(oversized.as_bytes()).is_empty());
	}

	#[test]
	fn native_canvas_needs_no_plugin_directory() {
		let mut rt = Runtime::native(Wake::Noop, crate::clock::Clock::default());
		assert!(rt.catalog().canvas);
		assert!(rt.catalog().plugins.is_empty());
		let mut link = rt
			.start_block(31, &BlockLaunch { kind: CANVAS.into(), ..BlockLaunch::default() }, 80, 24)
			.unwrap();
		rt.drain();
		link.write(&envelope(&change(json!({"md": "native canvas"}))));
		let state = saved(&rt.drain());
		assert_eq!(
			Canvas::from_state(&serde_json::from_str(&state).unwrap())
				.unwrap()
				.view
				.unwrap()["p"]["text"],
			"native canvas",
		);
		rt.reload(Switches::default());
		assert!(rt.catalog().canvas);
		assert!(rt.catalog().plugins.is_empty());
	}

	#[test]
	fn native_runtime_ignores_other_owners_and_pastes_and_restores() {
		let tmp = tempfile::tempdir().unwrap();
		let mut rt = runtime(&tmp);
		assert!(rt.catalog().plugins.is_empty());
		let launch = BlockLaunch { kind: CANVAS.into(), ..BlockLaunch::default() };
		let mut link = rt.start_block(19, &launch, 80, 24).unwrap();
		let start = rt.drain();
		let initial = Canvas::default();
		assert_eq!(start.as_slice(), &opening(19, &initial));
		let mut pane = screen();
		crate::block::feed_screen(&mut pane, 19, &start);
		assert_eq!(pane.title(), "Canvas");
		let surface = pane.surfaces().iter().find(|s| s.is_open()).unwrap();
		assert_eq!(surface.role(), Some("plugin.tern.canvas"));
		assert_eq!(surface.seq(), 1);
		assert!(surface.doc().get("main.__canvas").is_some());

		let change = change(json!({"title": "CI", "about": "Retry builds",
			"view": {"k": "col", "c": [text("status", "failing")]}}));
		let wire = envelope(&change);
		link.write(&wire[..20]);
		assert!(rt.drain().is_empty());
		link.write(&wire[20..]);
		let changed = rt.drain();
		let state = saved(&changed);
		let mut updated = Canvas::default();
		updated.apply(change).unwrap();
		let previous = Doc::from_json(&initial.tree()).unwrap();
		let next = Doc::from_json(&updated.tree()).unwrap();
		let mut bytes = Vec::new();
		super::super::title(&mut bytes, &updated.title);
		assert_eq!(&changed[..2], &[
			Out::SurfaceFrame {
				pane:  19,
				frame: super::super::frame(2, previous.ops(&next, SURFACE)),
			},
			Out::PaneBytes { pane: 19, bytes }
		]);
		crate::block::feed_screen(&mut pane, 19, &changed);
		assert_eq!(pane.title(), "CI");
		let surface = pane.surfaces().iter().find(|s| s.is_open()).unwrap();
		assert_eq!(surface.seq(), 2);
		assert_eq!(surface.doc().node_text("main.1.status"), Some("failing"));
		assert_eq!(Canvas::from_state(&serde_json::from_str(&state).unwrap()).unwrap(), updated);

		let attack =
			Change { owner: "other".into(), title: Some("Hijacked".into()), ..Change::default() };
		link.write(&envelope(&attack));
		link.paste(std::str::from_utf8(&wire).unwrap(), Vec::new());
		link.write(b"ordinary keys\x1b_tsp;e;{\"ev\":\"action\",\"act\":\"retry\"}\x1b\\");
		assert!(rt.drain().is_empty());
		assert_eq!(link.exit_status(), None);
		rt.reload(Switches::default());
		assert!(rt.drain().is_empty(), "reload must not restart a native canvas");

		drop(link);
		rt.drain();
		drop(rt);
		let rt = runtime(&tmp);
		let restored = BlockLaunch { state: Some(state), ..launch };
		let _link = rt.start_block(19, &restored, 120, 30).unwrap();
		let restored_out = rt.drain();
		assert_eq!(restored_out.as_slice(), &opening(19, &updated));
		let mut restored_pane = screen();
		crate::block::feed_screen(&mut restored_pane, 19, &restored_out);
		assert_eq!(restored_pane.title(), "CI");
		let surface = restored_pane
			.surfaces()
			.iter()
			.find(|s| s.is_open())
			.unwrap();
		assert_eq!(surface.seq(), 1);
		assert_eq!(surface.doc().node_text("main.1.status"), Some("failing"));
		assert!(
			rt.start_block(
				20,
				&BlockLaunch {
					kind: CANVAS.into(),
					state: Some("{\"v\":2}".into()),
					..BlockLaunch::default()
				},
				80,
				24
			)
			.is_err()
		);
	}
}
