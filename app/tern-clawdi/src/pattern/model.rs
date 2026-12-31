//! The coat pattern: base/eye/outline colors plus per-part spot grids.

use std::io;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{
	Number, Value,
	ser::{CompactFormatter, Formatter},
};
use stencil_color::{Rgb8, Rgba8};

/// Fur color when a pattern names none (or an invalid one).
pub const DEFAULT_BASE_COLOR: &str = "#1A1A1A";
/// Iris color when a pattern names none.
pub const DEFAULT_EYE_COLOR: &str = "#1A1A1A";
/// Sclera color when a pattern names none.
pub const DEFAULT_EYE_BG_COLOR: &str = "#FFFFFF";
/// Sticker outline color when a pattern names none.
pub const DEFAULT_OUTLINE_COLOR: &str = "#FFFFFF";

/// One painted cell of a part's design grid.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Spot {
	/// Grid column, 0 at the part's left edge.
	pub x:     i32,
	/// Grid row, 0 at the part's top edge.
	pub y:     i32,
	/// `#RRGGBB` fill.
	pub color: String,
}

/// A paintable body part; each owns one spot grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PatternPart {
	/// The head (face mask included).
	Head,
	/// The torso.
	Body,
	/// The tail.
	Tail,
	/// Front-left leg.
	LegFl,
	/// Front-right leg.
	LegFr,
	/// Rear-left leg.
	LegRl,
	/// Rear-right leg.
	LegRr,
	/// Left ear.
	EarL,
	/// Right ear.
	EarR,
}

impl PatternPart {
	/// Every part, in the editor's (and the file's) order.
	pub const ALL: [Self; 9] = [
		Self::Head,
		Self::Body,
		Self::Tail,
		Self::LegFl,
		Self::LegFr,
		Self::LegRl,
		Self::LegRr,
		Self::EarL,
		Self::EarR,
	];

	/// The stable identifier (`head`, `legFl`, …), the part's JSON key.
	pub const fn id(self) -> &'static str {
		match self {
			Self::Head => "head",
			Self::Body => "body",
			Self::Tail => "tail",
			Self::LegFl => "legFl",
			Self::LegFr => "legFr",
			Self::LegRl => "legRl",
			Self::LegRr => "legRr",
			Self::EarL => "earL",
			Self::EarR => "earR",
		}
	}

	/// The pose-tree element id that carries this part's pattern.
	pub const fn element_id(self) -> &'static str {
		match self {
			Self::Head => "head",
			Self::Body => "body",
			Self::Tail => "tail",
			Self::LegFl => "leg-fl",
			Self::LegFr => "leg-fr",
			Self::LegRl => "leg-rl",
			Self::LegRr => "leg-rr",
			Self::EarL => "ear-left",
			Self::EarR => "ear-right",
		}
	}

	/// The part a pose-tree element id paints, if any.
	pub fn for_element(id: &str) -> Option<Self> {
		Self::ALL.into_iter().find(|part| part.element_id() == id)
	}
}

/// A pet's coat: colors plus a spot list per part. Decoding is lenient
/// (every key optional) and always sanitizes, like the Swift app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PatternModel {
	/// The preset this pattern was loaded from, cleared once the user paints.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub selected_preset_id: Option<String>,
	/// Fur color.
	pub base_color:         String,
	/// Iris color (both eyes unless `odd_eye`).
	pub eye_color:          String,
	/// Sclera color.
	pub eye_bg_color:       String,
	/// Sticker outline color.
	pub outline_color:      String,
	/// Whether the eyes take `eye_color_left` / `eye_color_right`.
	pub odd_eye:            bool,
	/// Left iris color when `odd_eye`.
	pub eye_color_left:     String,
	/// Right iris color when `odd_eye`.
	pub eye_color_right:    String,
	/// Head spots.
	pub head:               Vec<Spot>,
	/// Body spots.
	pub body:               Vec<Spot>,
	/// Tail spots.
	pub tail:               Vec<Spot>,
	/// Front-left leg spots.
	pub leg_fl:             Vec<Spot>,
	/// Front-right leg spots.
	pub leg_fr:             Vec<Spot>,
	/// Rear-left leg spots.
	pub leg_rl:             Vec<Spot>,
	/// Rear-right leg spots.
	pub leg_rr:             Vec<Spot>,
	/// Left ear spots.
	pub ear_l:              Vec<Spot>,
	/// Right ear spots.
	pub ear_r:              Vec<Spot>,
}

impl Default for PatternModel {
	fn default() -> Self {
		Self {
			selected_preset_id: None,
			base_color:         DEFAULT_BASE_COLOR.to_owned(),
			eye_color:          DEFAULT_EYE_COLOR.to_owned(),
			eye_bg_color:       DEFAULT_EYE_BG_COLOR.to_owned(),
			outline_color:      DEFAULT_OUTLINE_COLOR.to_owned(),
			odd_eye:            false,
			eye_color_left:     DEFAULT_EYE_COLOR.to_owned(),
			eye_color_right:    DEFAULT_EYE_COLOR.to_owned(),
			head:               Vec::new(),
			body:               Vec::new(),
			tail:               Vec::new(),
			leg_fl:             Vec::new(),
			leg_fr:             Vec::new(),
			leg_rl:             Vec::new(),
			leg_rr:             Vec::new(),
			ear_l:              Vec::new(),
			ear_r:              Vec::new(),
		}
	}
}

/// The on-disk shape with every key optional.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LenientPattern {
	selected_preset_id: Option<String>,
	base_color:         Option<String>,
	eye_color:          Option<String>,
	eye_bg_color:       Option<String>,
	outline_color:      Option<String>,
	odd_eye:            Option<bool>,
	eye_color_left:     Option<String>,
	eye_color_right:    Option<String>,
	head:               Option<Vec<Spot>>,
	body:               Option<Vec<Spot>>,
	tail:               Option<Vec<Spot>>,
	leg_fl:             Option<Vec<Spot>>,
	leg_fr:             Option<Vec<Spot>>,
	leg_rl:             Option<Vec<Spot>>,
	leg_rr:             Option<Vec<Spot>>,
	ear_l:              Option<Vec<Spot>>,
	ear_r:              Option<Vec<Spot>>,
}

impl<'de> Deserialize<'de> for PatternModel {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		let raw = LenientPattern::deserialize(deserializer)?;
		let eye_color = raw
			.eye_color
			.unwrap_or_else(|| DEFAULT_EYE_COLOR.to_owned());
		let model = Self {
			selected_preset_id: raw.selected_preset_id,
			base_color: raw
				.base_color
				.unwrap_or_else(|| DEFAULT_BASE_COLOR.to_owned()),
			eye_bg_color: raw
				.eye_bg_color
				.unwrap_or_else(|| DEFAULT_EYE_BG_COLOR.to_owned()),
			outline_color: raw
				.outline_color
				.unwrap_or_else(|| DEFAULT_OUTLINE_COLOR.to_owned()),
			odd_eye: raw.odd_eye.unwrap_or(false),
			eye_color_left: raw.eye_color_left.unwrap_or_else(|| eye_color.clone()),
			eye_color_right: raw.eye_color_right.unwrap_or_else(|| eye_color.clone()),
			eye_color,
			head: raw.head.unwrap_or_default(),
			body: raw.body.unwrap_or_default(),
			tail: raw.tail.unwrap_or_default(),
			leg_fl: raw.leg_fl.unwrap_or_default(),
			leg_fr: raw.leg_fr.unwrap_or_default(),
			leg_rl: raw.leg_rl.unwrap_or_default(),
			leg_rr: raw.leg_rr.unwrap_or_default(),
			ear_l: raw.ear_l.unwrap_or_default(),
			ear_r: raw.ear_r.unwrap_or_default(),
		};
		Ok(model.sanitized())
	}
}

impl PatternModel {
	/// The spots painted on `part`.
	pub fn spots(&self, part: PatternPart) -> &[Spot] {
		match part {
			PatternPart::Head => &self.head,
			PatternPart::Body => &self.body,
			PatternPart::Tail => &self.tail,
			PatternPart::LegFl => &self.leg_fl,
			PatternPart::LegFr => &self.leg_fr,
			PatternPart::LegRl => &self.leg_rl,
			PatternPart::LegRr => &self.leg_rr,
			PatternPart::EarL => &self.ear_l,
			PatternPart::EarR => &self.ear_r,
		}
	}

	/// The spot list of `part`, mutably.
	pub const fn spots_mut(&mut self, part: PatternPart) -> &mut Vec<Spot> {
		match part {
			PatternPart::Head => &mut self.head,
			PatternPart::Body => &mut self.body,
			PatternPart::Tail => &mut self.tail,
			PatternPart::LegFl => &mut self.leg_fl,
			PatternPart::LegFr => &mut self.leg_fr,
			PatternPart::LegRl => &mut self.leg_rl,
			PatternPart::LegRr => &mut self.leg_rr,
			PatternPart::EarL => &mut self.ear_l,
			PatternPart::EarR => &mut self.ear_r,
		}
	}

	/// Iris color, `#1A1A1A` when invalid.
	pub fn resolved_eye_color(&self) -> String {
		hex_or_default(&self.eye_color, DEFAULT_EYE_COLOR)
	}

	/// Sclera color, `#FFFFFF` when invalid.
	pub fn resolved_eye_bg_color(&self) -> String {
		hex_or_default(&self.eye_bg_color, DEFAULT_EYE_BG_COLOR)
	}

	/// Outline color, `#FFFFFF` when invalid.
	pub fn resolved_outline_color(&self) -> String {
		hex_or_default(&self.outline_color, DEFAULT_OUTLINE_COLOR)
	}

	/// The left iris: its own color when `odd_eye`, the shared one otherwise.
	pub fn resolved_eye_color_left(&self) -> String {
		let shared = self.resolved_eye_color();
		if self.odd_eye {
			hex_or_default(&self.eye_color_left, &shared)
		} else {
			shared
		}
	}

	/// The right iris: its own color when `odd_eye`, the shared one otherwise.
	pub fn resolved_eye_color_right(&self) -> String {
		let shared = self.resolved_eye_color();
		if self.odd_eye {
			hex_or_default(&self.eye_color_right, &shared)
		} else {
			shared
		}
	}

	/// Normalized copy: blank preset id dropped, colors validated and
	/// upper-cased, spot coordinates clamped to ≥ 0, spot colors validated
	/// (falling back to the base color) and spots sorted by (y, x, color).
	/// Out-of-silhouette spots are kept: the silhouette only gates painting.
	pub fn sanitized(&self) -> Self {
		let mut p = self.clone();
		p.selected_preset_id = self
			.selected_preset_id
			.as_deref()
			.map(str::trim)
			.filter(|id| !id.is_empty())
			.map(str::to_owned);
		p.base_color = hex_or_default(&self.base_color, DEFAULT_BASE_COLOR);
		p.eye_color = hex_or_default(&self.eye_color, DEFAULT_EYE_COLOR);
		p.eye_bg_color = hex_or_default(&self.eye_bg_color, DEFAULT_EYE_BG_COLOR);
		p.outline_color = hex_or_default(&self.outline_color, DEFAULT_OUTLINE_COLOR);
		p.eye_color_left = hex_or_default(&self.eye_color_left, &p.eye_color);
		p.eye_color_right = hex_or_default(&self.eye_color_right, &p.eye_color);
		let base = p.base_color.clone();
		for part in PatternPart::ALL {
			let spots = p.spots_mut(part);
			for spot in spots.iter_mut() {
				spot.x = spot.x.max(0);
				spot.y = spot.y.max(0);
				spot.color = hex_or_default(&spot.color, &base);
			}
			spots.sort_by(|a, b| (a.y, a.x, &a.color).cmp(&(b.y, b.x, &b.color)));
		}
		p
	}

	/// A stable identity of the pattern's look: the sanitized pattern as
	/// sorted-key JSON, without the preset id.
	pub fn signature(&self) -> String {
		let mut sanitized = self.sanitized();
		sanitized.selected_preset_id = None;
		stable_json(&sanitized)
	}
}

/// `raw` trimmed and upper-cased when it is a `#RRGGBB` color, `fallback`
/// otherwise.
pub fn hex_or_default(raw: &str, fallback: &str) -> String {
	let trimmed = raw.trim();
	if parse_hex_rgb(trimmed).is_some() {
		trimmed.to_uppercase()
	} else {
		fallback.to_owned()
	}
}

/// A strict `#RRGGBB` color (exactly seven bytes).
pub fn parse_hex_rgb(raw: &str) -> Option<Rgb8> {
	if raw.len() != 7 || !raw.starts_with('#') {
		return None;
	}
	Rgba8::parse_hex(raw).map(Rgba8::rgb)
}

/// `value` as compact JSON with object keys sorted at every level (Swift's
/// `JSONEncoder` with `.sortedKeys`). Returns `null` for serialization errors
/// or nesting beyond what `serde_json` can read back.
pub fn stable_json<T: Serialize>(value: &T) -> String {
	// `to_value` would recurse through the entire input before we could
	// check its depth. Bound the first traversal as well as the value we
	// subsequently sort, print and drop.
	let mut serializer = serde_json::Serializer::with_formatter(Vec::new(), BoundedJson::default());
	let Ok(mut json) = value
		.serialize(&mut serializer)
		.and_then(|()| serde_json::from_slice::<Value>(&serializer.into_inner()))
	else {
		return "null".into();
	};
	json.sort_all_objects();
	json.to_string()
}

#[derive(Default)]
struct BoundedJson {
	depth: usize,
	key:   bool,
}

impl BoundedJson {
	fn enter(&mut self) -> io::Result<()> {
		// serde_json's default reader rejects the 128th open container.
		if self.depth == 127 {
			return Err(io::Error::other("JSON nesting limit"));
		}
		self.depth += 1;
		Ok(())
	}
}

impl Formatter for BoundedJson {
	fn begin_array<W: io::Write + ?Sized>(&mut self, writer: &mut W) -> io::Result<()> {
		self.enter()?;
		CompactFormatter.begin_array(writer)
	}

	fn end_array<W: io::Write + ?Sized>(&mut self, writer: &mut W) -> io::Result<()> {
		self.depth -= 1;
		CompactFormatter.end_array(writer)
	}

	fn begin_object<W: io::Write + ?Sized>(&mut self, writer: &mut W) -> io::Result<()> {
		self.enter()?;
		CompactFormatter.begin_object(writer)
	}

	fn end_object<W: io::Write + ?Sized>(&mut self, writer: &mut W) -> io::Result<()> {
		self.depth -= 1;
		CompactFormatter.end_object(writer)
	}

	// Match `to_value`: numbers become JSON Numbers, except that map keys
	// are strings and keep their original spelling and range.
	fn begin_object_key<W: io::Write + ?Sized>(
		&mut self,
		writer: &mut W,
		first: bool,
	) -> io::Result<()> {
		self.key = true;
		CompactFormatter.begin_object_key(writer, first)
	}

	fn end_object_key<W: io::Write + ?Sized>(&mut self, writer: &mut W) -> io::Result<()> {
		self.key = false;
		CompactFormatter.end_object_key(writer)
	}

	fn write_f32<W: io::Write + ?Sized>(&mut self, writer: &mut W, value: f32) -> io::Result<()> {
		if self.key {
			CompactFormatter.write_f32(writer, value)
		} else {
			self.write_f64(writer, f64::from(value))
		}
	}

	fn write_i128<W: io::Write + ?Sized>(&mut self, writer: &mut W, value: i128) -> io::Result<()> {
		if !self.key && Number::from_i128(value).is_none() {
			return Err(io::Error::other("integer out of range"));
		}
		CompactFormatter.write_i128(writer, value)
	}

	fn write_u128<W: io::Write + ?Sized>(&mut self, writer: &mut W, value: u128) -> io::Result<()> {
		if !self.key && Number::from_u128(value).is_none() {
			return Err(io::Error::other("integer out of range"));
		}
		CompactFormatter.write_u128(writer, value)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn decode_is_lenient_and_sanitizes() {
		let model: PatternModel = serde_json::from_str(
			r##"{"baseColor":" #ff8800 ","eyeColor":"bad","selectedPresetId":"  ","head":[{"x":-2,"y":3,"color":"nope"},{"x":1,"y":0,"color":"#00ff00"}]}"##,
		)
		.unwrap();
		assert_eq!(model.base_color, "#FF8800");
		assert_eq!(model.eye_color, DEFAULT_EYE_COLOR);
		assert_eq!(model.eye_color_left, DEFAULT_EYE_COLOR);
		assert_eq!(model.selected_preset_id, None);
		assert_eq!(model.head, vec![Spot { x: 1, y: 0, color: "#00FF00".into() }, Spot {
			x:     0,
			y:     3,
			color: "#FF8800".into(),
		},]);
	}

	#[test]
	fn odd_eye_resolution() {
		let mut model = PatternModel {
			eye_color: "#112233".into(),
			eye_color_left: "#AABBCC".into(),
			..PatternModel::default()
		};
		assert_eq!(model.resolved_eye_color_left(), "#112233");
		model.odd_eye = true;
		assert_eq!(model.resolved_eye_color_left(), "#AABBCC");
		model.eye_color_right = "zz".into();
		assert_eq!(model.resolved_eye_color_right(), "#112233");
	}

	#[test]
	fn stable_json_sorts_nested_keys_without_reordering_arrays() {
		let value = serde_json::json!({"z": [{"b": 2, "a": 1}, null, [], {}], "a": "[]{}\""});
		assert_eq!(stable_json(&value), r#"{"a":"[]{}\"","z":[{"a":1,"b":2},null,[],{}]}"#);
	}

	#[test]
	fn stable_json_bounds_nesting_not_width() {
		let mut value = serde_json::json!(true);
		for level in 0..127 {
			value = if level % 2 == 0 {
				Value::Array(vec![value])
			} else {
				Value::Object(serde_json::Map::from_iter([("k".into(), value)]))
			};
		}
		let text = stable_json(&value);
		assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), value);
		assert_eq!(stable_json(&[value]), "null");

		let wide = vec![vec![42]; 512];
		assert_eq!(serde_json::from_str::<Vec<Vec<i32>>>(&stable_json(&wide)).unwrap(), wide);
	}

	#[test]
	fn stable_json_keeps_number_precision_and_rejects_out_of_range_values() {
		let map = std::collections::BTreeMap::from([(u128::MAX, 0.1_f32)]);
		let json: Value = serde_json::from_str(&stable_json(&map)).unwrap();
		assert_eq!(json[u128::MAX.to_string()].as_f64(), Some(f64::from(0.1_f32)));
		assert_eq!(stable_json(&[1, u128::MAX]), "null");
		assert_eq!(stable_json(&i128::MIN), "null");
	}

	#[test]
	fn signature_ignores_preset_id_and_spot_order() {
		let a = PatternModel {
			selected_preset_id: Some("calico-cat".into()),
			tail: vec![Spot { x: 2, y: 1, color: "#ffffff".into() }, Spot {
				x:     0,
				y:     0,
				color: "#000000".into(),
			}],
			..PatternModel::default()
		};
		let mut b = a.clone();
		b.selected_preset_id = None;
		b.tail.reverse();
		assert_eq!(a.signature(), b.signature());
		assert!(
			a.signature()
				.starts_with(r##"{"baseColor":"#1A1A1A","body":[]"##)
		);
	}
}
