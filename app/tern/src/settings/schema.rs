//! Preference metadata derived by walking Settings' real serde deserializer:
//! what plugins' `cx.settings` and Carly describe, and the sections
//! [`Settings::changes`] keeps only the changed fields of.

use serde::{
	Deserialize,
	de::{self, DeserializeSeed, MapAccess, Visitor},
};
use serde_json::{Value, json};
use stencil_term::prompt_bar::design::Parts;

use super::{Settings, agents::TurnAlerts};

/// The shape serde requests for one preference, without constructing settings.
#[derive(Default)]
pub struct Shape {
	/// The storage kind requested by serde.
	pub(crate) kind:     &'static str,
	/// Serialized enum variant spellings.
	pub(crate) variants: &'static [&'static str],
	/// The numeric storage bounds before preference clamps.
	pub(crate) range:    Option<Value>,
	/// Whether serde reads an optional value.
	pub(crate) nullable: bool,
}

/// Whether the dotted `key` names a struct of preferences (`cursor`,
/// `sqlite.drop`), not one preference: dotted keys reach into it, and
/// `settings.json` keeps only its changed fields. Maps (`keybinds`), lists
/// and enums are single preferences.
pub fn is_section(key: &str) -> bool {
	shape(key).kind == "object"
}

/// Reads one field's type through its actual Deserialize implementation.
pub fn shape(key: &str) -> Shape {
	let mut shape = Shape::default();
	let path: Vec<_> = key.split('.').collect();
	match path.as_slice() {
		// `prompt_parts` reads through a lenient wrapper serde can't see
		// into: the parts themselves are probed.
		["prompt_parts"] => shape.kind = "object",
		["prompt_parts", rest @ ..] => {
			let _ = Parts::deserialize(Probe { path: rest, shape: &mut shape });
		},
		// It also reads the switch it was, through any value.
		["agents", "notify_turn_finished"] => {
			let _ = TurnAlerts::deserialize(Probe { path: &[], shape: &mut shape });
		},
		_ => {
			let _ = Settings::deserialize(Probe { path: &path, shape: &mut shape });
		},
	}
	shape
}

struct Probe<'a, 'b> {
	path:  &'a [&'a str],
	shape: &'b mut Shape,
}

impl Probe<'_, '_> {
	fn found<T>(self, kind: &'static str) -> Result<T, de::value::Error> {
		self.shape.kind = kind;
		Err(de::Error::custom("preference metadata collected"))
	}
}

macro_rules! scalar {
	($name:ident, $kind:literal) => {
		fn $name<V: Visitor<'de>>(self, _: V) -> Result<V::Value, Self::Error> {
			self.found($kind)
		}
	};
	($name:ident, $ty:ty) => {
		fn $name<V: Visitor<'de>>(self, _: V) -> Result<V::Value, Self::Error> {
			self.shape.range = Some(json!({"min": <$ty>::MIN, "max": <$ty>::MAX}));
			self.found("integer")
		}
	};
}

impl<'de> de::Deserializer<'de> for Probe<'_, '_> {
	type Error = de::value::Error;

	scalar!(deserialize_any, "any");

	scalar!(deserialize_bool, "boolean");

	scalar!(deserialize_i8, i8);

	scalar!(deserialize_i16, i16);

	scalar!(deserialize_i32, i32);

	scalar!(deserialize_i64, i64);

	scalar!(deserialize_u8, u8);

	scalar!(deserialize_u16, u16);

	scalar!(deserialize_u32, u32);

	scalar!(deserialize_u64, u64);

	scalar!(deserialize_f32, "number");

	scalar!(deserialize_f64, "number");

	scalar!(deserialize_char, "string");

	scalar!(deserialize_str, "string");

	scalar!(deserialize_string, "string");

	scalar!(deserialize_bytes, "array");

	scalar!(deserialize_byte_buf, "array");

	scalar!(deserialize_unit, "null");

	scalar!(deserialize_seq, "array");

	scalar!(deserialize_map, "table");

	scalar!(deserialize_identifier, "string");

	scalar!(deserialize_ignored_any, "any");

	fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
		self.shape.nullable = true;
		visitor.visit_some(self)
	}

	fn deserialize_struct<V: Visitor<'de>>(
		self,
		_: &'static str,
		_: &'static [&'static str],
		visitor: V,
	) -> Result<V::Value, Self::Error> {
		if self.path.is_empty() {
			return self.found("object");
		}
		visitor.visit_map(Field { probe: self, emitted: false })
	}

	fn deserialize_enum<V: Visitor<'de>>(
		self,
		_: &'static str,
		variants: &'static [&'static str],
		_: V,
	) -> Result<V::Value, Self::Error> {
		self.shape.variants = variants;
		self.found("enum")
	}

	fn deserialize_newtype_struct<V: Visitor<'de>>(
		self,
		_: &'static str,
		visitor: V,
	) -> Result<V::Value, Self::Error> {
		visitor.visit_newtype_struct(self)
	}

	fn deserialize_unit_struct<V: Visitor<'de>>(
		self,
		_: &'static str,
		_: V,
	) -> Result<V::Value, Self::Error> {
		self.found("null")
	}

	fn deserialize_tuple<V: Visitor<'de>>(self, _: usize, _: V) -> Result<V::Value, Self::Error> {
		self.found("array")
	}

	fn deserialize_tuple_struct<V: Visitor<'de>>(
		self,
		_: &'static str,
		_: usize,
		_: V,
	) -> Result<V::Value, Self::Error> {
		self.found("array")
	}
}

struct Field<'a, 'b> {
	probe:   Probe<'a, 'b>,
	emitted: bool,
}

impl<'de> MapAccess<'de> for Field<'_, '_> {
	type Error = de::value::Error;

	fn next_key_seed<K: DeserializeSeed<'de>>(
		&mut self,
		seed: K,
	) -> Result<Option<K::Value>, Self::Error> {
		if self.emitted {
			return Ok(None);
		}
		self.emitted = true;
		seed
			.deserialize(de::value::StrDeserializer::new(self.probe.path[0]))
			.map(Some)
	}

	fn next_value_seed<V: DeserializeSeed<'de>>(
		&mut self,
		seed: V,
	) -> Result<V::Value, Self::Error> {
		seed.deserialize(Probe { path: &self.probe.path[1..], shape: self.probe.shape })
	}
}
