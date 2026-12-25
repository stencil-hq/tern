//! Typed values: how a bare number declares each longhand, and length text
//! that parses back to the same length.

use stencil_css::{
	DeclValue, Length, LengthContext, Property, Transform, Value, lerp_transforms, parse_inline,
	parse_inline_value, parse_value, transform_matrix,
};

/// The value `css` declares for `property`.
fn parsed(property: Property, css: &str) -> Value {
	let declarations = parse_inline_value(property, css).unwrap();
	match declarations.as_slice() {
		[d] if d.property == property => match &d.value {
			DeclValue::Value(v) => v.clone(),
			other => panic!("{css}: {other:?}"),
		},
		other => panic!("{css}: {other:?}"),
	}
}

#[test]
fn single_value_bindings_preserve_priority_but_cannot_overwrite_siblings() {
	let margin = parse_inline_value(Property::Margin, "var(--gap) !important;").unwrap();
	assert!(
		matches!(&margin[..], [d] if d.important && matches!(&d.value, DeclValue::Unresolved(v) if v.as_str() == "var(--gap)"))
	);
	assert!(parse_inline_value(Property::Color, "var(--ink); width: 0").is_err());
	assert!(parse_inline_value(Property::FontFamily, r#""a;b", serif"#).is_ok());
}

#[test]
fn important_accepts_comments_and_escapes_without_changing_the_value() {
	let decls = parse_inline(r"width: 12px !/* c */important; --gap: var(--x)!\69 mportant", None);
	assert_eq!(decls.len(), 2);
	assert!(decls.iter().all(|d| d.important));
	assert!(matches!(decls[0].value, DeclValue::Value(Value::Length(Length::Px(12.0)))));
	assert!(
		matches!(&decls[1].value, DeclValue::Custom { value, .. } if value.as_str() == "var(--x)")
	);
}

#[test]
fn a_bare_number_takes_the_unit_the_property_reads() {
	assert_eq!(Property::Top.coerce(12.0.into()), Some(Value::Length(Length::Px(12.0))));
	assert_eq!(Property::Width.coerce(3.into()), Some(Value::Length(Length::Px(3.0))));
	assert_eq!(Property::LineHeight.coerce(1.5.into()), Some(Value::Number(1.5)), "unitless");
	assert_eq!(Property::Opacity.coerce(0.5.into()), Some(Value::Number(0.5)));
	assert_eq!(Property::Opacity.coerce(1.5.into()), Some(Value::Number(1.0)), "alpha clamps");
	assert_eq!(Property::ZIndex.coerce(3.into()), Some(Value::Integer(3)));
	assert_eq!(Property::ZIndex.coerce(Value::Number(3.0)), Some(Value::Integer(3)));
	assert_eq!(Property::Display.coerce(1.0.into()), None, "keywords take no number");
	assert_eq!(Property::AnimationDelay.coerce(1.0.into()), None, "times need a unit");
	let length = Value::Length(Length::Percent(50.0));
	assert_eq!(Property::Top.coerce(length.clone()), Some(length), "typed values pass");
}

#[test]
fn coerced_numbers_match_what_css_parses() {
	for (property, n, css) in [
		(Property::Top, 12.0, "12px"),
		(Property::BorderTopLeftRadius, 4.0, "4px"),
		(Property::StrokeDasharray, 2.0, "2"),
		(Property::StrokeWidth, 1.5, "1.5"),
		(Property::FlexGrow, 2.0, "2"),
		(Property::FontWeight, 600.0, "600"),
		(Property::Order, 2.0, "2"),
		(Property::LineClamp, 3.0, "3"),
	] {
		assert_eq!(property.number_value(n), Some(parsed(property, css)), "{}", property.name());
	}
}

#[test]
fn lengths_print_as_css_that_parses_back() {
	assert_eq!(Length::Px(9.6).to_string(), "9.6px");
	assert_eq!(Length::Px(17.0).to_string(), "17px");
	let cases = [
		"calc(100% - 20px)",
		"calc((100% + 2em) * 3)",
		"calc(50% / 2 + 1em)",
		"calc(min(10px, 5%) + 1em)",
		"calc(max(1vw, 10px, 2em) - 3px)",
	];
	for css in cases {
		let Value::Length(length) = parsed(Property::Width, css) else {
			panic!("{css}")
		};
		let printed = length.to_string();
		assert_eq!(parsed(Property::Width, &printed), Value::Length(length), "{css} → {printed}");
	}
}

#[test]
fn filter_amounts_reject_negative_values_but_accept_extended_ranges() {
	for function in ["brightness", "contrast", "grayscale", "invert", "opacity", "saturate", "sepia"]
	{
		for amount in ["-0.1", "-10%"] {
			let mut errors = Vec::new();
			let _ = parse_inline(&format!("filter:{function}({amount})"), Some(&mut errors));
			assert!(!errors.is_empty(), "{function}({amount}) must be invalid");
		}
		// Upper bounds are applied at use/interpolation time, not rejected.
		parsed(Property::Filter, &format!("{function}(200%)"));
	}
	parsed(Property::Filter, "hue-rotate(-450deg)");
	assert_eq!(
		parsed(Property::MixBlendMode, "plus-lighter"),
		Value::Keyword(stencil_css::Keyword::PlusLighter),
	);
}

#[test]
fn transform_constructors_match_parsed_transforms() {
	assert_eq!(
		Value::from([
			Transform::translate(3.0, Length::Percent(50.0)),
			Transform::from([Transform::translate_y(2.0), Transform::scale(1.5)]),
			Transform::default(),
			Transform::rotate(45.0),
		]),
		parsed(Property::Transform, "translate(3px, 50%) translateY(2px) scale(1.5) rotate(45deg)"),
	);
}

#[test]
fn transform_composition_has_no_group_boundaries() {
	let a = Transform::from([Transform::translate_x(4.0), Transform::rotate(360.0)]);
	let b =
		Transform::from([Transform::perspective_none(), Transform::rotate3d(1.0, 2.0, 3.0, 90.0)]);
	let composed: Transform = [a, b, Transform::skew(15.0, 0.0)].into_iter().collect();
	assert_eq!(
		composed,
		transform(
			"translateX(4px) rotate(1turn) perspective(none) rotate3d(1,2,3,90deg) skewX(15deg)"
		)
	);
}

fn transform(css: &str) -> Transform {
	let Value::Transforms(ops) = parsed(Property::Transform, css) else {
		panic!("expected transform list: {css}");
	};
	ops
}

#[test]
fn transform_mismatch_keeps_turns_and_resolves_only_the_suffix_against_the_box() {
	let end = transform("rotate(360deg) scale(1)");
	for (css, width, x) in [
		("rotate(0deg) translateX(40px)", 100.0, -20.0),
		("rotate(0deg) translateX(50%)", 100.0, -25.0),
		("rotate(0deg) translateX(50%)", 200.0, -50.0),
	] {
		let halfway = lerp_transforms(&transform(css), &end, 0.5);
		let m = transform_matrix(&halfway, &LengthContext::default(), width, 80.0);
		assert!((m.x_axis.x + 1.0).abs() < 1e-5, "{css}: {m:?}");
		assert!((m.w_axis.x - x).abs() < 1e-4, "{css}: {m:?}");
	}

	// The relative prefix is not part of either matrix and must not be applied
	// twice.
	let half = lerp_transforms(
		&transform("translateX(10%) scale(2)"),
		&transform("translateX(30%) translateY(50%)"),
		0.5,
	);
	let m = transform_matrix(&half, &LengthContext::default(), 200.0, 80.0);
	assert_eq!((m.w_axis.x, m.w_axis.y), (40.0, 20.0));
	assert_eq!(m.x_axis.x, 1.5);
}

#[test]
fn transform_singular_suffix_is_discrete_without_losing_the_prefix() {
	let a = transform("translateX(0px) scale(0) rotate(40deg)");
	let b = transform("translateX(80px) rotate(90deg)");
	for (t, scale) in [(0.25, 0.0), (0.75, 1.0)] {
		let mid = lerp_transforms(&a, &b, t);
		let m = transform_matrix(&mid, &LengthContext::default(), 0.0, 0.0);
		assert_eq!(m.w_axis.x, t * 80.0);
		assert!((m.x_axis.y - scale).abs() < 1e-5);
	}
}

#[test]
fn perspective_keeps_authored_depth_but_clamps_before_projection_and_interpolation() {
	let none = transform("perspective(none)");
	let projection = |ops: &Transform| {
		transform_matrix(ops, &LengthContext::default(), 80.0, 50.0)
			.z_axis
			.w
	};
	assert_eq!(projection(&none), 0.0);
	assert!(!none.is_empty());
	for css in ["perspective(0px)", "perspective(0.5px)", "perspective(1px)"] {
		let near = transform(css);
		assert_eq!(Value::from(near.clone()).to_string(), css);
		assert_eq!(projection(&near), -1.0);
		assert_eq!(projection(&lerp_transforms(&none, &near, 0.5)), -0.5);
	}
	assert_eq!(projection(&transform("perspective(500px)")), -0.002);
	for bad in ["-1px", "10%", "calc(100% - 1px)"] {
		assert!(parse_value(Property::Perspective, bad).is_err());
		assert!(parse_value(Property::Transform, &format!("perspective({bad})")).is_err());
	}
}
