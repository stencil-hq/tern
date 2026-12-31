use crate::text::html_wrap::{NormalizedHtmlText, PlannedHtmlLine, plan_html_lines};
use crate::text::{HtmlWhiteSpace, TextMeasurer, TextStyle};
use std::{borrow::Cow, ops::Range};

use super::css::{extract_style_property_with_checkpoints, parse_css_px_value};
use crate::svg::pipeline::{
    checkpoint_loop, extract_exact_double_quoted_attr_with_checkpoints, find_with_checkpoints,
};

#[derive(Clone, Debug)]
pub(super) enum HtmlTextFragment {
    Text {
        text: String,
        white_space: HtmlWhiteSpace,
        font: InlineFont,
        // Common ancestry depth and mode at the boundary with the previous text leaf.
        boundary_white_space: Option<(usize, HtmlWhiteSpace)>,
    },
    HardBreak,
}

/// Font attributes that can vary within a line without changing the line box.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct InlineFont {
    pub(super) weight: Option<String>,
    pub(super) style: Option<String>,
}

impl InlineFont {
    fn differs_from(&self, base: &TextStyle) -> bool {
        self.weight != base.font_weight || self.style != base.font_style
    }

    fn measure(&self, text: &str, measurer: &dyn TextMeasurer, base: &TextStyle) -> f64 {
        let style = TextStyle {
            font_weight: self.weight.clone(),
            font_style: self.style.clone(),
            ..base.clone()
        };
        measurer.measure_html_line_width_px(text, &style)
    }
}

/// Normalized text with the font overrides attached to byte ranges. Wrapping can
/// trim or split those ranges, but never changes the font of surviving text.
#[derive(Default)]
pub(super) struct NormalizedLabel {
    pub(super) text: NormalizedHtmlText,
    overrides: Vec<(Range<usize>, InlineFont)>,
}

impl NormalizedLabel {
    pub(super) fn parts<'a>(
        &'a self,
        start: usize,
        text: &'a str,
    ) -> impl Iterator<Item = (&'a str, Option<&'a InlineFont>)> {
        let index = self.overrides.partition_point(|(range, _)| range.end <= start);
        let mut overrides = self.overrides[index..].iter().peekable();
        let mut offset = start;
        let mut rest = text;
        std::iter::from_fn(move || {
            if rest.is_empty() {
                return None;
            }
            let (len, font) = match overrides.peek() {
                Some((range, _)) if offset < range.start => (range.start - offset, None),
                Some((range, font)) => {
                    let len = range.end - offset;
                    overrides.next();
                    (len, Some(font))
                }
                None => (rest.len(), None),
            };
            let (part, remaining) = rest.split_at(len.min(rest.len()));
            rest = remaining;
            offset += part.len();
            Some((part, font))
        })
    }

    fn add_font(&mut self, start: usize, font: &InlineFont, base: &TextStyle) {
        let end = self.text.len();
        if start == end || !font.differs_from(base) {
            return;
        }
        if let Some((range, previous)) = self.overrides.last_mut()
            && range.end == start && previous == font
        {
            range.end = end;
        } else {
            self.overrides.push((start..end, font.clone()));
        }
    }
}

fn replace_with_checkpoint<E>(
    input: &str,
    needle: &str,
    replacement: &str,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<String, E> {
    if needle.is_empty() {
        checkpoint()?;
        return Ok(input.to_string());
    }
    let mut output = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some(relative) = find_with_checkpoints(&input[cursor..], needle, checkpoint)? {
        let start = cursor + relative;
        output.push_str(&input[cursor..start]);
        output.push_str(replacement);
        cursor = start + needle.len();
    }
    output.push_str(&input[cursor..]);
    checkpoint()?;
    Ok(output)
}

fn decode_mermaid_entity_placeholders<'a, E>(
    text: &'a str,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Cow<'a, str>, E> {
    if !text.contains('ﬂ') && !text.contains('¶') {
        return Ok(Cow::Borrowed(text));
    }

    let restored = replace_with_checkpoint(text, "ﬂ°°", "&#", checkpoint)?;
    let restored = replace_with_checkpoint(&restored, "ﬂ°", "&", checkpoint)?;
    replace_with_checkpoint(&restored, "¶ß", ";", checkpoint).map(Cow::Owned)
}

fn decode_html_entities<E>(
    text: &str,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<String, E> {
    checkpoint()?;
    let mut current = text.to_string();
    for _ in 0..3 {
        checkpoint()?;
        if !current.contains('&') && !current.contains('ﬂ') && !current.contains('¶') {
            break;
        }
        // Mermaid's placeholders are not HTML entities. Restore that wrapper first,
        // then let the shared HTML entity decoder handle the browser-facing syntax.
        let restored = decode_mermaid_entity_placeholders(&current, checkpoint)?;
        checkpoint()?;
        let next = decode_html_entities_streaming(restored.as_ref(), checkpoint)?;
        if next == current {
            break;
        }
        current = next;
    }
    Ok(current)
}

fn decode_html_entities_streaming<E>(
    text: &str,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<String, E> {
    use merman_core::entities::{
        DecodedHtmlFragment, visit_decoded_html_entity_fragments_with_checkpoints,
    };

    let mut output = String::with_capacity(text.len());
    visit_decoded_html_entity_fragments_with_checkpoints(text, &mut *checkpoint, |fragment| {
        match fragment {
            DecodedHtmlFragment::Borrowed(value) => output.push_str(value),
            DecodedHtmlFragment::Scalar(value) => output.push(value),
        }
        Ok(())
    })?;
    Ok(output)
}

fn normalize_html_source_newlines<E>(
    text: &str,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<String, E> {
    let mut result = String::with_capacity(text.len());
    let mut previous_cr = false;
    for (index, ch) in text.chars().enumerate() {
        checkpoint_loop(index, checkpoint)?;
        if ch == '\n' && previous_cr {
            previous_cr = false;
            continue;
        }
        previous_cr = ch == '\r';
        result.push(if previous_cr { '\n' } else { ch });
    }
    checkpoint()?;
    Ok(result)
}

pub(super) fn normalized_foreign_object_text<E>(
    fragments: &[HtmlTextFragment],
    base: &TextStyle,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<NormalizedLabel, E> {
    let mut normalized = NormalizedLabel::default();
    for (index, fragment) in fragments.iter().enumerate() {
        checkpoint_loop(index, checkpoint)?;
        match fragment {
            HtmlTextFragment::HardBreak => normalized.text.hard_break(),
            HtmlTextFragment::Text {
                text,
                white_space,
                font,
                boundary_white_space,
            } => {
                if let Some((depth, mode)) = boundary_white_space {
                    normalized.text.inline_boundary(*depth, *mode);
                }
                // HTML parsing normalizes literal source CR before resolving character references.
                let text = normalize_html_source_newlines(text, checkpoint)?;
                // Mermaid's literal escape is an explicit break independently of CSS mode.
                for (part_index, part) in text.split("\\n").enumerate() {
                    if part_index > 0 {
                        normalized.text.hard_break();
                    }
                    let start = normalized.text.len();
                    let decoded = decode_html_entities(part, checkpoint)?;
                    normalized.text.append(&decoded, *white_space, checkpoint)?;
                    normalized.add_font(start, font, base);
                }
            }
        }
    }
    checkpoint()?;
    Ok(normalized)
}

pub(super) fn wrap_html_text<E>(
    label: &NormalizedLabel,
    max_width: Option<f64>,
    measurer: &dyn TextMeasurer,
    style: &TextStyle,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<PlannedHtmlLine>, E> {
    let uniform = label.overrides.is_empty();
    plan_html_lines(
        &label.text,
        max_width,
        if uniform { measurer.begin_html_line_width(style) } else { None },
        &mut |start, text| {
            if uniform {
                return Ok(measurer.measure_html_line_width_px(text, style));
            }
            Ok(label.parts(start, text).map(|(part, font)| {
                match font {
                    Some(font) => font.measure(part, measurer, style),
                    None => measurer.measure_html_line_width_px(part, style),
                }
            }).sum())
        },
        checkpoint,
    )
}

pub(super) fn extract_inline_html_style_property<E>(
    html: &str,
    property: &str,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Option<String>, E> {
    let Some(style) = extract_exact_double_quoted_attr_with_checkpoints(html, "style", checkpoint)?
    else {
        return Ok(None);
    };
    extract_style_property_with_checkpoints(style, property, checkpoint)
}

pub(super) fn foreign_object_html_wrapping<E>(
    tag: &str,
    inner: &str,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Option<f64>, E> {
    // Width belongs to the label container; wrapping permissions belong to each text run.
    let css_width = extract_inline_html_style_property(inner, "width", checkpoint)?
        .and_then(|value| parse_css_px_value(&value));
    let max_width = extract_inline_html_style_property(inner, "max-width", checkpoint)?
        .and_then(|value| parse_css_px_value(&value));
    let attr_width = extract_exact_double_quoted_attr_with_checkpoints(tag, "width", checkpoint)?
        .and_then(|value| value.parse::<f64>().ok());
    let width = match (css_width, max_width) {
        (Some(width), Some(maximum)) => Some(width.min(maximum)),
        _ => css_width.or(max_width).or(attr_width),
    }
    .filter(|width| width.is_finite() && *width > 0.0);
    checkpoint()?;
    Ok(width)
}

#[cfg(test)]
mod tests {
    use super::{NormalizedLabel, foreign_object_html_wrapping, wrap_html_text};
    use crate::text::html_wrap::{HtmlWhiteSpace, NormalizedHtmlText};
    use crate::text::{DeterministicTextMeasurer, TextStyle};
    use std::convert::Infallible;

    #[test]
    fn break_spaces_fallback_reuses_layout_lines_with_trailing_spaces() {
        let measurer =
            DeterministicTextMeasurer::default().with_width_callback(|text, _| text.len() as f64);
        let mut checkpoint = || Ok::<_, Infallible>(());
        let text = NormalizedLabel {
            text: NormalizedHtmlText::single_mode(
                "iiii iiii iiii iiii iiii iiii",
                HtmlWhiteSpace::BreakSpaces,
            ),
            ..Default::default()
        };
        let lines = wrap_html_text(
            &text,
            Some(9.5),
            measurer.as_ref(),
            &TextStyle::default(),
            &mut checkpoint,
        )
        .unwrap();
        let lines = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(lines, ["iiii ", "iiii ", "iiii ", "iiii ", "iiii iiii"]);
    }

    #[test]
    fn normal_fallback_keeps_existing_trimmed_line_behavior() {
        let measurer =
            DeterministicTextMeasurer::default().with_width_callback(|text, _| text.len() as f64);
        let mut checkpoint = || Ok::<_, Infallible>(());
        let text = NormalizedLabel {
            text: NormalizedHtmlText::single_mode(
                "iiii iiii iiii iiii iiii iiii",
                HtmlWhiteSpace::Normal,
            ),
            ..Default::default()
        };
        let lines = wrap_html_text(
            &text,
            Some(9.5),
            measurer.as_ref(),
            &TextStyle::default(),
            &mut checkpoint,
        )
        .unwrap();
        let lines = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(lines, ["iiii iiii", "iiii iiii", "iiii iiii"]);
    }

    #[test]
    fn nowrap_remains_unwrapped_and_break_spaces_errors_propagate() {
        let mut checkpoint = || Ok::<_, Infallible>(());
        let width = foreign_object_html_wrapping(
            r#"<foreignObject width="9.5">"#,
            r#"<div style="white-space: nowrap; width: 9.5px">iiii iiii</div>"#,
            &mut checkpoint,
        )
        .unwrap();
        let measurer = DeterministicTextMeasurer::default();
        let text = NormalizedLabel {
            text: NormalizedHtmlText::single_mode("iiii iiii", HtmlWhiteSpace::Nowrap),
            ..Default::default()
        };
        let lines = wrap_html_text(
            &text,
            width,
            &measurer,
            &TextStyle::default(),
            &mut checkpoint,
        )
        .unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "iiii iiii");
        let mut checkpoint = || Err::<(), _>("canceled");
        let result = wrap_html_text(
            &text,
            width,
            &measurer,
            &TextStyle::default(),
            &mut checkpoint,
        );
        assert_eq!(result.unwrap_err(), "canceled");
    }
}
