//! Compiling schema documents into an arena of [`Node`]s, and resolving the
//! references between them.

use std::collections::HashMap;

use regex::Regex;
use serde_json::Value as Json;

use super::{
	SchemaError,
	uri::{self, escape_token},
};

/// A compiled subschema: an index into [`Store::nodes`].
pub(super) type Id = u32;

/// The JSON Schema dialect a resource is written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Draft {
	/// Draft 4 (and 3): `id`, boolean `exclusiveMaximum`.
	D4,
	/// Draft 6.
	D6,
	/// Draft 7.
	D7,
	/// 2019-09: `$recursiveRef`, `$anchor`.
	D2019,
	/// 2020-12: `prefixItems`, `$dynamicRef`.
	D2020,
}

impl Draft {
	fn from_uri(uri: &str) -> Option<Self> {
		if uri.contains("draft-04") || uri.contains("draft-03") {
			Some(Self::D4)
		} else if uri.contains("draft-06") {
			Some(Self::D6)
		} else if uri.contains("draft-07") {
			Some(Self::D7)
		} else if uri.contains("2019-09") {
			Some(Self::D2019)
		} else if uri.contains("2020-12") {
			Some(Self::D2020)
		} else {
			None
		}
	}
}

/// A JSON type set as bits of [`Node::types`].
pub(super) mod ty {
	pub const NULL: u8 = 1;
	pub const BOOLEAN: u8 = 2;
	pub const OBJECT: u8 = 4;
	pub const ARRAY: u8 = 8;
	pub const NUMBER: u8 = 16;
	pub const INTEGER: u8 = 32;
	pub const STRING: u8 = 64;

	/// The bit of type name `name`.
	pub fn parse(name: &str) -> u8 {
		match name {
			"null" => NULL,
			"boolean" => BOOLEAN,
			"object" => OBJECT,
			"array" => ARRAY,
			"number" => NUMBER,
			"integer" => INTEGER,
			"string" => STRING,
			_ => 0,
		}
	}
}

/// A dynamic reference: `$dynamicRef` (with the anchor it names) or
/// `$recursiveRef` (without).
#[derive(Debug)]
pub(super) struct Dynamic {
	/// The slot of its static resolution.
	pub slot:   u32,
	/// The `$dynamicAnchor` name; `None` for `$recursiveRef`.
	pub anchor: Option<String>,
}

/// A compiled subschema.
#[derive(Debug, Default)]
pub(super) struct Node {
	/// A boolean schema (`true` accepts anything, `false` nothing).
	pub always:                 Option<bool>,
	/// The innermost resource (`$id`) it belongs to.
	pub resource:               u32,
	/// Allowed types ([`ty`] bits; 0: any).
	pub types:                  u8,
	pub enumeration:            Option<Vec<Json>>,
	pub constant:               Option<Json>,
	pub properties:             Vec<(String, Id)>,
	/// `properties` by name, when there are many.
	pub property_index:         Option<HashMap<String, Id>>,
	pub pattern_properties:     Vec<(Regex, Id)>,
	pub additional:             Option<Id>,
	pub required:               Vec<String>,
	/// `prefixItems` (or the array form of `items`).
	pub prefix:                 Vec<Id>,
	/// The items after [`Self::prefix`]: `items` (2020-12, or the schema
	/// form) or `additionalItems`.
	pub rest:                   Option<Id>,
	pub contains:               Option<Id>,
	pub min_contains:           Option<u64>,
	pub max_contains:           Option<u64>,
	pub min_items:              Option<u64>,
	pub max_items:              Option<u64>,
	pub unique:                 bool,
	pub min_length:             Option<u64>,
	pub max_length:             Option<u64>,
	pub pattern:                Option<(Regex, String)>,
	pub minimum:                Option<f64>,
	pub maximum:                Option<f64>,
	pub exclusive_minimum:      Option<f64>,
	pub exclusive_maximum:      Option<f64>,
	pub multiple_of:            Option<f64>,
	pub min_properties:         Option<u64>,
	pub max_properties:         Option<u64>,
	pub property_names:         Option<Id>,
	pub dependent_required:     Vec<(String, Vec<String>)>,
	pub dependent_schemas:      Vec<(String, Id)>,
	pub all_of:                 Vec<Id>,
	pub any_of:                 Vec<Id>,
	pub one_of:                 Vec<Id>,
	pub not:                    Option<Id>,
	pub when:                   Option<Id>,
	pub then:                   Option<Id>,
	pub otherwise:              Option<Id>,
	/// `$ref`: a slot of [`Store::refs`].
	pub reference:              Option<u32>,
	pub dynamic:                Option<Dynamic>,
	pub unevaluated_properties: Option<Id>,
	pub unevaluated_items:      Option<Id>,
	pub title:                  Option<String>,
	pub description:            Option<String>,
	pub markdown:               Option<String>,
	pub default:                Option<Json>,
	pub examples:               Vec<Json>,
	pub deprecated:             bool,
	/// VS Code's `deprecationMessage`.
	pub deprecation:            Option<String>,
	/// VS Code's `patternErrorMessage`.
	pub pattern_message:        Option<String>,
	pub format:                 Option<String>,
}

impl Node {
	/// Whether it rejects everything (`false`, `not: {}`).
	pub fn is_false(&self) -> bool {
		self.always == Some(false)
	}

	/// The subschema of property `name`.
	pub fn property(&self, name: &str) -> Option<Id> {
		match &self.property_index {
			Some(index) => index.get(name).copied(),
			None => self
				.properties
				.iter()
				.find(|(n, _)| n == name)
				.map(|&(_, id)| id),
		}
	}
}

/// A schema resource: a document or a subschema with its own `$id`.
#[derive(Debug)]
pub(super) struct Resource {
	/// Its absolute URI, without fragment.
	pub uri:              String,
	/// Its root subschema.
	pub root:             Id,
	/// `$anchor`s (and `$dynamicAnchor`s, draft-7 `$id: "#name"`).
	pub anchors:          HashMap<String, Id>,
	/// `$dynamicAnchor`s.
	pub dynamic_anchors:  HashMap<String, Id>,
	/// Its root says `$recursiveAnchor: true`.
	pub recursive_anchor: bool,
	/// The document it is in ([`Store::docs`]) and the JSON Pointer of its
	/// root there.
	pub doc:              usize,
	pub pointer:          String,
	pub draft:            Draft,
}

/// A `$ref` (or dynamic reference) and where it leads once known.
#[derive(Debug)]
pub(super) struct Slot {
	/// Its absolute URI.
	pub uri:    String,
	pub target: Option<Id>,
}

/// Every compiled document and the links between them.
#[derive(Debug, Default)]
pub(super) struct Store {
	pub nodes:      Vec<Node>,
	pub resources:  Vec<Resource>,
	/// Resources by URI.
	pub by_uri:     HashMap<String, u32>,
	/// Subschemas by `uri#pointer`.
	pub by_pointer: HashMap<String, Id>,
	/// The source documents, for references into places no keyword compiles.
	pub docs:       Vec<Json>,
	pub refs:       Vec<Slot>,
	/// Compiled patterns by source (`None`: the regex crate refuses it).
	pub patterns:   HashMap<String, Option<Regex>>,
}

/// Where a subschema being compiled sits: the resources around it and its
/// pointer within each.
struct Scope {
	locations: Vec<(u32, String)>,
	resource:  u32,
	draft:     Draft,
	doc:       usize,
}

const MAX_DEPTH: usize = 512;

impl Store {
	/// Compiles document `doc` retrieved from `uri`; returns its root.
	pub fn add_doc(&mut self, uri: &str, doc: Json) -> Result<Id, SchemaError> {
		if !doc.is_object() && !doc.is_boolean() {
			return Err(SchemaError::Invalid(format!("expected an object or a boolean at {uri}")));
		}
		let uri = uri::strip_fragment(uri).to_owned();
		let draft = doc
			.get("$schema")
			.and_then(Json::as_str)
			.and_then(Draft::from_uri)
			.unwrap_or(Draft::D2020);
		let index = self.docs.len();
		let resource = self.new_resource(uri, index, String::new(), draft);
		self.resources[resource as usize].root = self.nodes.len() as Id;
		let mut scope =
			Scope { locations: vec![(resource, String::new())], resource, draft, doc: index };
		let root = self.compile(&doc, &mut scope, 0);
		self.docs.push(doc);
		self.link();
		Ok(root)
	}

	fn new_resource(&mut self, uri: String, doc: usize, pointer: String, draft: Draft) -> u32 {
		let id = self.resources.len() as u32;
		self.by_uri.entry(uri.clone()).or_insert(id);
		self.resources.push(Resource {
			uri,
			root: 0,
			anchors: HashMap::new(),
			dynamic_anchors: HashMap::new(),
			recursive_anchor: false,
			doc,
			pointer,
			draft,
		});
		id
	}

	/// Compiles `value` at `scope`.
	fn compile(&mut self, value: &Json, scope: &mut Scope, depth: usize) -> Id {
		let id = self.nodes.len() as Id;
		self
			.nodes
			.push(Node { resource: scope.resource, ..Node::default() });
		for (resource, pointer) in &scope.locations {
			let key = format!("{}#{pointer}", self.resources[*resource as usize].uri);
			self.by_pointer.entry(key).or_insert(id);
		}
		let obj = match value {
			Json::Bool(b) => {
				self.nodes[id as usize].always = Some(*b);
				return id;
			},
			Json::Object(obj) if depth < MAX_DEPTH => obj,
			// Not a schema: accept anything rather than refuse the document.
			_ => {
				self.nodes[id as usize].always = Some(true);
				return id;
			},
		};

		let outer = (scope.resource, scope.draft, scope.locations.len());
		if let Some(draft) = obj
			.get("$schema")
			.and_then(Json::as_str)
			.and_then(Draft::from_uri)
		{
			scope.draft = draft;
		}
		let id_key = if scope.draft == Draft::D4 {
			"id"
		} else {
			"$id"
		};
		if let Some(own) = obj.get(id_key).and_then(Json::as_str) {
			let base = self.resources[scope.resource as usize].uri.clone();
			if let Some(anchor) = own.strip_prefix('#') {
				if !anchor.is_empty() {
					self.resources[scope.resource as usize]
						.anchors
						.insert(anchor.to_owned(), id);
				}
			} else {
				let uri = uri::strip_fragment(&uri::resolve(&base, own)).to_owned();
				// The resource's own URI (a document naming itself) is nothing new.
				if uri != base {
					let pointer = self.doc_pointer(scope);
					let resource = self.new_resource(uri, scope.doc, pointer, scope.draft);
					self.resources[resource as usize].root = id;
					let key = format!("{}#", self.resources[resource as usize].uri);
					self.by_pointer.entry(key).or_insert(id);
					scope.resource = resource;
					scope.locations.push((resource, String::new()));
					self.nodes[id as usize].resource = resource;
				}
			}
		}
		let resource = scope.resource;
		let base = self.resources[resource as usize].uri.clone();
		if let Some(anchor) = obj.get("$anchor").and_then(Json::as_str) {
			self.resources[resource as usize]
				.anchors
				.insert(anchor.to_owned(), id);
		}
		if let Some(anchor) = obj.get("$dynamicAnchor").and_then(Json::as_str) {
			let res = &mut self.resources[resource as usize];
			res.anchors.entry(anchor.to_owned()).or_insert(id);
			res.dynamic_anchors.entry(anchor.to_owned()).or_insert(id);
		}
		if obj.get("$recursiveAnchor") == Some(&Json::Bool(true))
			&& self.resources[resource as usize].root == id
		{
			self.resources[resource as usize].recursive_anchor = true;
		}

		let mut node = Node { resource, ..Node::default() };
		if let Some(r) = obj.get("$ref").and_then(Json::as_str) {
			node.reference = Some(self.slot(uri::resolve(&base, r)));
		}
		if let Some(r) = obj.get("$dynamicRef").and_then(Json::as_str) {
			let target = uri::resolve(&base, r);
			let anchor = uri::split(&target).1;
			let anchor = (!anchor.is_empty() && !anchor.starts_with('/')).then(|| anchor.to_owned());
			node.dynamic = Some(Dynamic { slot: self.slot(target), anchor });
		} else if let Some(r) = obj.get("$recursiveRef").and_then(Json::as_str) {
			node.dynamic = Some(Dynamic { slot: self.slot(uri::resolve(&base, r)), anchor: None });
		}

		node.types = match obj.get("type") {
			Some(Json::String(name)) => ty::parse(name),
			Some(Json::Array(names)) => names
				.iter()
				.filter_map(Json::as_str)
				.map(ty::parse)
				.fold(0, |a, b| a | b),
			_ => 0,
		};
		node.enumeration = obj.get("enum").and_then(Json::as_array).cloned();
		node.constant = obj.get("const").cloned();

		let count = |key: &str| obj.get(key).and_then(as_count);
		let number = |key: &str| obj.get(key).and_then(Json::as_f64);
		node.min_items = count("minItems");
		node.max_items = count("maxItems");
		node.unique = obj.get("uniqueItems") == Some(&Json::Bool(true));
		node.min_contains = count("minContains");
		node.max_contains = count("maxContains");
		node.min_length = count("minLength");
		node.max_length = count("maxLength");
		node.min_properties = count("minProperties");
		node.max_properties = count("maxProperties");
		node.multiple_of = number("multipleOf").filter(|m| *m > 0.0);
		node.minimum = number("minimum");
		node.maximum = number("maximum");
		match obj.get("exclusiveMinimum") {
			Some(Json::Bool(true)) => node.exclusive_minimum = node.minimum.take(),
			Some(n) => node.exclusive_minimum = n.as_f64(),
			None => {},
		}
		match obj.get("exclusiveMaximum") {
			Some(Json::Bool(true)) => node.exclusive_maximum = node.maximum.take(),
			Some(n) => node.exclusive_maximum = n.as_f64(),
			None => {},
		}
		if let Some(source) = obj.get("pattern").and_then(Json::as_str) {
			node.pattern = self.regex(source).map(|re| (re, source.to_owned()));
		}
		node.required = strings(obj.get("required"));
		if let Some(Json::Object(deps)) = obj.get("dependentRequired") {
			node.dependent_required = deps
				.iter()
				.map(|(k, v)| (k.clone(), strings(Some(v))))
				.collect();
		}

		let text = |key: &str| obj.get(key).and_then(Json::as_str).map(str::to_owned);
		node.title = text("title");
		node.description = text("description");
		node.markdown = text("markdownDescription");
		node.default = obj.get("default").cloned();
		node.examples = obj
			.get("examples")
			.and_then(Json::as_array)
			.cloned()
			.unwrap_or_default();
		node.deprecation = text("deprecationMessage");
		node.deprecated =
			obj.get("deprecated") == Some(&Json::Bool(true)) || node.deprecation.is_some();
		node.pattern_message = text("patternErrorMessage");
		node.format = text("format");

		// Subschemas.
		let mut sub = |this: &mut Self, path: &[&str], value: &Json| -> Id {
			let marks: Vec<usize> = scope.locations.iter().map(|(_, p)| p.len()).collect();
			for (_, pointer) in &mut scope.locations {
				for token in path {
					pointer.push('/');
					pointer.push_str(&escape_token(token));
				}
			}
			let id = this.compile(value, scope, depth + 1);
			for ((_, pointer), mark) in scope.locations.iter_mut().zip(marks) {
				pointer.truncate(mark);
			}
			id
		};
		let map_of = |this: &mut Self,
		              sub: &mut dyn FnMut(&mut Self, &[&str], &Json) -> Id,
		              key: &str|
		 -> Vec<(String, Id)> {
			match obj.get(key) {
				Some(Json::Object(map)) => map
					.iter()
					.map(|(name, v)| (name.clone(), sub(this, &[key, name], v)))
					.collect(),
				_ => Vec::new(),
			}
		};
		let list_of = |this: &mut Self,
		               sub: &mut dyn FnMut(&mut Self, &[&str], &Json) -> Id,
		               key: &str|
		 -> Vec<Id> {
			match obj.get(key) {
				Some(Json::Array(list)) => list
					.iter()
					.enumerate()
					.map(|(i, v)| sub(this, &[key, &i.to_string()], v))
					.collect(),
				_ => Vec::new(),
			}
		};
		let one = |this: &mut Self,
		           sub: &mut dyn FnMut(&mut Self, &[&str], &Json) -> Id,
		           key: &str|
		 -> Option<Id> { obj.get(key).map(|v| sub(this, &[key], v)) };

		for key in ["$defs", "definitions"] {
			map_of(self, &mut sub, key);
		}
		node.properties = map_of(self, &mut sub, "properties");
		if node.properties.len() > 12 {
			node.property_index = Some(
				node
					.properties
					.iter()
					.map(|(n, id)| (n.clone(), *id))
					.collect(),
			);
		}
		for (source, id) in map_of(self, &mut sub, "patternProperties") {
			if let Some(re) = self.regex(&source) {
				node.pattern_properties.push((re, id));
			}
		}
		node.additional = one(self, &mut sub, "additionalProperties");
		node.property_names = one(self, &mut sub, "propertyNames");
		node.dependent_schemas = map_of(self, &mut sub, "dependentSchemas");
		if let Some(Json::Object(deps)) = obj.get("dependencies") {
			for (name, dep) in deps {
				if dep.is_array() {
					node
						.dependent_required
						.push((name.clone(), strings(Some(dep))));
				} else {
					let id = sub(self, &["dependencies", name], dep);
					node.dependent_schemas.push((name.clone(), id));
				}
			}
		}

		let prefix = list_of(self, &mut sub, "prefixItems");
		match obj.get("items") {
			Some(Json::Array(_)) => {
				node.prefix = list_of(self, &mut sub, "items");
				node.rest = one(self, &mut sub, "additionalItems");
			},
			Some(items) => {
				node.prefix = prefix;
				node.rest = Some(sub(self, &["items"], items));
			},
			None => {
				node.prefix = prefix;
				if obj.contains_key("prefixItems") {
					node.rest = one(self, &mut sub, "additionalItems");
				}
			},
		}
		node.contains = one(self, &mut sub, "contains");
		node.all_of = list_of(self, &mut sub, "allOf");
		node.any_of = list_of(self, &mut sub, "anyOf");
		node.one_of = list_of(self, &mut sub, "oneOf");
		node.not = one(self, &mut sub, "not");
		node.when = one(self, &mut sub, "if");
		node.then = one(self, &mut sub, "then");
		node.otherwise = one(self, &mut sub, "else");
		node.unevaluated_properties = one(self, &mut sub, "unevaluatedProperties");
		node.unevaluated_items = one(self, &mut sub, "unevaluatedItems");

		self.nodes[id as usize] = node;
		scope.resource = outer.0;
		scope.draft = outer.1;
		scope.locations.truncate(outer.2);
		id
	}

	/// The pointer of the subschema being compiled from its document's root.
	fn doc_pointer(&self, scope: &Scope) -> String {
		scope
			.locations
			.first()
			.map_or_else(String::new, |(resource, pointer)| {
				format!("{}{pointer}", self.resources[*resource as usize].pointer)
			})
	}

	fn regex(&mut self, source: &str) -> Option<Regex> {
		if let Some(re) = self.patterns.get(source) {
			return re.clone();
		}
		let re = Regex::new(source).ok();
		if re.is_none() {
			tracing::debug!(pattern = source, "schema pattern the regex crate cannot compile");
		}
		self.patterns.insert(source.to_owned(), re.clone());
		re
	}

	fn slot(&mut self, uri: String) -> u32 {
		self.refs.push(Slot { uri, target: None });
		(self.refs.len() - 1) as u32
	}

	/// Resolves every reference it can.
	fn link(&mut self) {
		loop {
			let mut progress = false;
			for i in 0..self.refs.len() {
				if self.refs[i].target.is_some() {
					continue;
				}
				let uri = self.refs[i].uri.clone();
				if let Some(target) = self.resolve(&uri) {
					self.refs[i].target = Some(target);
					progress = true;
				}
			}
			if !progress {
				break;
			}
		}
	}

	/// The subschema at absolute `uri`, compiling it when it sits where no
	/// keyword compiled it.
	fn resolve(&mut self, uri: &str) -> Option<Id> {
		let (doc, fragment) = uri::split(uri);
		let resource = *self.by_uri.get(doc)?;
		let fragment = uri::percent_decode(fragment);
		if fragment.is_empty() {
			return Some(self.resources[resource as usize].root);
		}
		if !fragment.starts_with('/') {
			return self.resources[resource as usize]
				.anchors
				.get(&fragment)
				.copied();
		}
		let key = format!("{doc}#{fragment}");
		if let Some(&id) = self.by_pointer.get(&key) {
			return Some(id);
		}
		let res = &self.resources[resource as usize];
		let (index, draft) = (res.doc, res.draft);
		let value = self
			.docs
			.get(index)?
			.pointer(&format!("{}{fragment}", res.pointer))?
			.clone();
		let mut scope = Scope { locations: vec![(resource, fragment)], resource, draft, doc: index };
		Some(self.compile(&value, &mut scope, 0))
	}

	/// The documents unresolved references name that it does not hold.
	pub fn missing(&self) -> Vec<String> {
		let mut out: Vec<String> = Vec::new();
		for slot in &self.refs {
			if slot.target.is_some() {
				continue;
			}
			let doc = uri::strip_fragment(&slot.uri);
			if !doc.is_empty() && !self.by_uri.contains_key(doc) && !out.iter().any(|d| d == doc) {
				out.push(doc.to_owned());
			}
		}
		out
	}
}

/// A non-negative integer keyword's value (`2` or `2.0`).
fn as_count(value: &Json) -> Option<u64> {
	value.as_u64().or_else(|| {
		value
			.as_f64()
			.filter(|f| *f >= 0.0 && f.fract() == 0.0)
			.map(|f| f as u64)
	})
}

fn strings(value: Option<&Json>) -> Vec<String> {
	value
		.and_then(Json::as_array)
		.map_or_else(Vec::new, |list| {
			list
				.iter()
				.filter_map(Json::as_str)
				.map(str::to_owned)
				.collect()
		})
}
