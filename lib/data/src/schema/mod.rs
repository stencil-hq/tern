//! JSON Schema (drafts 4, 6, 7, 2019-09 and 2020-12): validation of a
//! document's values and what the schema says may go where.
//!
//! A [`Schema`] is compiled from its document; `$ref`s to other documents
//! are listed by [`Schema::missing`] for the caller to fetch ([`crate::net`])
//! and [`Schema::add`]. [`catalog`] finds the schema for a file: the one it
//! declares, else the match for its name in `SchemaStore`'s catalog.

pub mod catalog;
mod compile;
mod describe;
mod uri;
mod validate;

#[cfg(test)]
mod tests;

use serde_json::Value as Json;

use crate::Seg;

/// Why a schema cannot be used.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum SchemaError {
	/// The document is not a schema (not an object or boolean, a keyword of
	/// the wrong type).
	#[error("not a JSON Schema: {0}")]
	Invalid(String),
}

/// A compiled schema with the documents its references reach.
#[derive(Debug)]
pub struct Schema {
	store: compile::Store,
	root:  compile::Id,
}

/// How bad a [`Problem`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
	/// The value breaks the schema.
	Error,
	/// The value is allowed but discouraged (`deprecated`).
	Warning,
}

/// A fix for a [`Problem`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fix {
	/// Rename the key (an unknown property close to a known one).
	Rename(String),
	/// Replace the value (an enum value close to the one written).
	Value(Json),
}

/// A value the schema rejects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
	/// Where, from the root.
	pub path:     Vec<Seg>,
	/// The key at `path` is at fault rather than its value (an unknown
	/// property).
	pub key:      bool,
	/// What is wrong, in a sentence.
	pub message:  String,
	/// How bad.
	pub severity: Severity,
	/// A fix, when one is likely.
	pub fix:      Option<Fix>,
}

/// A JSON type a schema allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Type {
	/// `null`.
	Null,
	/// `true` or `false`.
	Boolean,
	/// An object.
	Object,
	/// An array.
	Array,
	/// Any number.
	Number,
	/// An integer.
	Integer,
	/// A string.
	String,
}

/// A property an object may have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Property {
	/// Its name.
	pub name:        String,
	/// What it is for (`description`, else `markdownDescription` as text).
	pub description: Option<String>,
	/// The object must have it.
	pub required:    bool,
	/// The schema discourages it.
	pub deprecated:  bool,
	/// The types it may take (empty: any).
	pub types:       Vec<Type>,
}

/// What a schema says about the value at a path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Info {
	/// `title`.
	pub title:       Option<String>,
	/// `description`, else `markdownDescription` as text.
	pub description: Option<String>,
	/// The types allowed (empty: any).
	pub types:       Vec<Type>,
	/// The values allowed when the schema lists them (`enum`, `const`, the
	/// consts of `oneOf`/`anyOf` branches), in schema order.
	pub choices:     Vec<Json>,
	/// `default`.
	pub default:     Option<Json>,
	/// `examples`.
	pub examples:    Vec<Json>,
	/// `deprecated`.
	pub deprecated:  bool,
	/// `format` (`date-time`, `uri`, `color`, …).
	pub format:      Option<String>,
	/// For objects: the properties it names, in schema order.
	pub properties:  Vec<Property>,
	/// For objects: whether properties it does not name are allowed.
	pub open:        bool,
	/// A link to documentation for the value, when the schema gives one.
	pub link:        Option<String>,
}

impl Schema {
	/// Compiles `doc`, retrieved from `uri` (an absolute URL or file path,
	/// the base its relative references resolve against).
	///
	/// Every draft applies the keywords beside a `$ref` too, as editors do.
	///
	/// # Errors
	///
	/// [`SchemaError::Invalid`] when `doc` is not a schema.
	pub fn new(doc: Json, uri: &str) -> Result<Self, SchemaError> {
		let mut store = compile::Store::default();
		let root = store.add_doc(uri, doc)?;
		Ok(Self { store, root })
	}

	/// The absolute URIs of documents its references name that it does not
	/// hold yet: fetch each and [`Self::add`] it.
	pub fn missing(&self) -> Vec<String> {
		self.store.missing()
	}

	/// Whether every reference has a target, including fragments within
	/// documents already present. An unknown local anchor is unresolved
	/// even though there is no document left to fetch.
	pub fn is_resolved(&self) -> bool {
		self.store.refs.iter().all(|slot| slot.target.is_some())
	}

	/// Expressions in `pattern` and `patternProperties` the regex engine
	/// could not compile. Validation skips these, so callers requiring every
	/// constraint to apply can reject the schema before using it.
	pub fn unsupported_patterns(&self) -> impl Iterator<Item = &str> {
		self
			.store
			.patterns
			.iter()
			.filter_map(|(source, re)| re.is_none().then_some(source.as_str()))
	}

	/// Adds document `doc`, retrieved from `uri`, for references to reach.
	///
	/// # Errors
	///
	/// [`SchemaError::Invalid`] when `doc` is not a schema.
	pub fn add(&mut self, uri: &str, doc: Json) -> Result<(), SchemaError> {
		self.store.add_doc(uri, doc).map(drop)
	}

	/// Whether `instance` passes validation, stopping at the first error
	/// without collecting diagnostics. As with [`Self::validate`], unresolved
	/// references accept anything.
	pub fn is_valid(&self, instance: &Json) -> bool {
		self.store.is_valid(self.root, instance)
	}

	/// Every problem of `instance`, in document order. References it cannot
	/// reach accept anything.
	pub fn validate(&self, instance: &Json) -> Vec<Problem> {
		let issues = self.store.issues(self.root, instance);
		let mut keyed: Vec<(Vec<usize>, Problem)> = issues
			.into_iter()
			.map(|i| (order(instance, &i.problem.path), i.problem))
			.collect();
		keyed.sort_by(|a, b| a.0.cmp(&b.0));
		let mut out: Vec<Problem> = Vec::with_capacity(keyed.len());
		for (_, problem) in keyed {
			let repeated = out
				.iter()
				.rev()
				.take_while(|p| p.path == problem.path)
				.any(|p| *p == problem);
			if !repeated {
				out.push(problem);
			}
		}
		out
	}

	/// What the schema says about the value at `path` of `instance` (the
	/// value itself need not exist yet: its parent's schema answers), with
	/// `if`/`then`, `oneOf` and `anyOf` branches chosen by `instance`.
	pub fn describe(&self, instance: &Json, path: &[Seg]) -> Info {
		self.store.describe(self.root, instance, path)
	}
}

/// Where `path` sits in `instance`'s document order: each step's position
/// among its siblings.
fn order(instance: &Json, path: &[Seg]) -> Vec<usize> {
	let mut at = Some(instance);
	path
		.iter()
		.map(|seg| match (seg, at) {
			(Seg::Key(k), Some(Json::Object(map))) => {
				let position = map.keys().position(|key| key == k);
				at = map.get(k);
				position.unwrap_or(usize::MAX)
			},
			(Seg::Index(i), Some(Json::Array(items))) => {
				at = items.get(*i);
				*i
			},
			_ => {
				at = None;
				usize::MAX
			},
		})
		.collect()
}
