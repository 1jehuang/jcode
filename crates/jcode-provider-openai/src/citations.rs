//! Render Responses URL annotations without guessing a URL from a search ID.
//!
//! Indices are character offsets in the original part, not UTF-8 byte offsets.
//! Do not omit unresolved native references until after applying annotations.

use pulldown_cmark::{Event, Parser, Tag};
use serde_json::Value;
use std::ops::Range;

const PREFIX: &str = "\u{e200}cite\u{e202}";
const END: char = '\u{e201}';
const MAX_MARKER: usize = 1024;

fn turn_reference(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("turn") else {
        return false;
    };
    let kind = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    let index = kind.trim_start_matches(|c: char| c.is_ascii_alphabetic());
    kind.len() < rest.len()
        && index.len() < kind.len()
        && !index.is_empty()
        && index.bytes().all(|b| b.is_ascii_digit())
}

fn markers(text: &str) -> impl Iterator<Item = Range<usize>> {
    text.match_indices(PREFIX).filter_map(|(start, _)| {
        let tail = &text[start..];
        let end = tail[..tail.floor_char_boundary(MAX_MARKER)].find(END)?;
        tail[PREFIX.len()..end]
            .split('\u{e202}')
            .all(turn_reference)
            .then_some(start..start + end + END.len_utf8())
    })
}

fn code_ranges(text: &str) -> Vec<Range<usize>> {
    Parser::new(text)
        .into_offset_iter()
        .filter_map(|(event, range)| {
            matches!(event, Event::Code(_) | Event::Start(Tag::CodeBlock(_))).then_some(range)
        })
        .collect()
}

pub(super) fn omit_markers(text: &str) -> String {
    if !text.contains(PREFIX) {
        return text.to_owned();
    }
    let code = code_ranges(text);
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    for marker in markers(text) {
        if code.iter().any(|range| range.contains(&marker.start)) {
            continue;
        }
        output.push_str(&text[cursor..marker.start]);
        cursor = marker.end;
        // Drop one orphan separator, never indentation or Markdown line breaks.
        let next = text[cursor..].chars().next();
        if output.ends_with(' ')
            && !output.ends_with("  ")
            && next
                .is_none_or(|ch| ch.is_whitespace() || ".,;:!?)]}。，、；：！？）】".contains(ch))
        {
            output.pop();
        }
    }
    output.push_str(&text[cursor..]);
    output
}

/// Keep only a possible split control sequence between deltas. Normal text,
/// including text following a citation, never waits for completion metadata.
pub(super) fn visible_delta(held: &mut String, delta: String) -> String {
    if held.is_empty() && !delta.contains('\u{e200}') {
        return delta;
    }
    held.push_str(&delta);
    let mut ready = std::mem::take(held);
    if let Some(start) = ready.rfind('\u{e200}') {
        let tail = &ready[start..];
        if tail.len() < MAX_MARKER
            && (PREFIX.starts_with(tail)
                || tail.strip_prefix(PREFIX).is_some_and(|ids| {
                    ids.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '\u{e202}')
                }))
        {
            *held = ready.split_off(start);
        }
    }
    omit_markers(&ready)
}

pub(super) fn render_annotated_text(text: &str, annotations: Option<&Value>) -> String {
    let Some(annotations) = annotations
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    else {
        return omit_markers(text);
    };
    let code = code_ranges(text);
    let markers: Vec<_> = markers(text).collect();
    let boundaries: Vec<usize> = text
        .char_indices()
        .map(|(index, _)| index)
        .chain(std::iter::once(text.len()))
        .collect();
    let mut citations = Vec::new();
    for annotation in annotations {
        if annotation.get("type").and_then(Value::as_str) != Some("url_citation") {
            continue;
        }
        let Some((start, end, link, destination)) = (|| {
            let start = annotation.get("start_index")?.as_u64()?;
            let end = annotation.get("end_index")?.as_u64()?;
            // Validate against the actual character table before narrowing offsets.
            if start >= boundaries.len() as u64 || end >= boundaries.len() as u64 {
                return None;
            }
            let mut start = boundaries[start as usize];
            let mut end = boundaries[end as usize];
            if start > end {
                return None;
            }
            // Some endpoints annotate only the ID inside the control sequence.
            // Never splice Markdown into the middle of a reference or code.
            for marker in &markers {
                if marker.contains(&start) {
                    start = marker.start;
                }
                if end > marker.start && end < marker.end {
                    end = marker.end;
                }
            }
            if code
                .iter()
                .any(|range| range.contains(&start) || (range.start < end && end < range.end))
            {
                return None;
            }
            let url = annotation.get("url")?.as_str()?;
            // URL parsers also accept relative-looking forms such as
            // `https:example.org`. Only emit explicit absolute destinations.
            let (scheme, rest) = url.split_once("://")?;
            let parsed = match reqwest::Url::parse(url) {
                Ok(parsed) => parsed,
                Err(_) => {
                    eprintln!("Ignoring citation annotation with an invalid URL");
                    return None;
                }
            };
            // Never make file:, javascript:, or terminal-control payloads clickable.
            if !matches!(parsed.scheme(), "http" | "https")
                || !scheme.eq_ignore_ascii_case(parsed.scheme())
                || rest.starts_with(['/', '\\'])
                || parsed.host_str().is_none()
                || url.chars().any(char::is_control)
            {
                return None;
            }
            let title = annotation
                .get("title")
                .and_then(Value::as_str)
                .filter(|title| !title.trim().is_empty())
                .unwrap_or(url);
            let mut label = String::new();
            for ch in title.chars() {
                if ch.is_control() {
                    label.push(' ');
                } else {
                    if ch.is_ascii_punctuation() {
                        label.push('\\');
                    }
                    label.push(ch);
                }
            }
            // Angle-bracket destinations avoid unbalanced URL parentheses. Only
            // Markdown delimiters are encoded, the URL still comes from OpenAI.
            let destination = url
                .replace(' ', "%20")
                .replace('<', "%3C")
                .replace('>', "%3E")
                .replace('\\', "%5C");
            Some((
                start,
                end,
                format!("[{label}](<{destination}>)"),
                destination,
            ))
        })() else {
            continue;
        };
        // The OAuth backend can already return a Markdown citation covering
        // the annotation's URL. Keep that source rather than appending a
        // second link to the same destination (observed in a live smoke test).
        let cited = &text[start..end];
        if cited.contains(&format!("]({destination})"))
            || cited.contains(&format!("](<{destination}>)"))
        {
            continue;
        }
        citations.push((start, end, link));
    }
    // Stable ordering preserves multiple sources sharing the same citation span.
    citations.sort_by_key(|(start, end, _)| (*start, *end));
    let mut rendered = String::new();
    let mut cursor = 0;
    let mut index = 0;
    while index < citations.len() {
        let (start, end, _) = &citations[index];
        let (start, end) = (*start, *end);
        let mut links = Vec::new();
        while index < citations.len() && citations[index].0 == start && citations[index].1 == end {
            let link = &citations[index].2;
            if !links.contains(&link) {
                links.push(link);
            }
            index += 1;
        }
        if start < cursor {
            // Ambiguous overlapping spans must not eat already-rendered prose.
            continue;
        }
        rendered.push_str(&text[cursor..start]);
        let cited = &text[start..end];
        let trimmed = cited.trim();
        let is_marker = trimmed.starts_with(PREFIX)
            && trimmed.ends_with(END)
            && !trimmed[..trimmed.len() - END.len_utf8()].contains(END);
        if is_marker {
            // Preserve whitespace surrounding a marker covered by the annotation.
            rendered.push_str(&cited[..cited.len() - cited.trim_start().len()]);
        } else {
            // Some APIs annotate ordinary prose rather than an opaque marker.
            // Keep that prose and attach its source instead of replacing a claim.
            rendered.push_str(cited);
            if !rendered.ends_with(char::is_whitespace) {
                rendered.push(' ');
            }
        }
        for (index, link) in links.iter().enumerate() {
            if index > 0 {
                rendered.push(' ');
            }
            rendered.push_str(link);
        }
        if is_marker {
            rendered.push_str(&cited[cited.trim_end().len()..]);
        }
        cursor = end;
    }
    rendered.push_str(&text[cursor..]);
    if rendered.contains(PREFIX) {
        omit_markers(&rendered)
    } else {
        rendered
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn citation(text: &str, marker: &str, url: &str, title: &str) -> Value {
        let start = text[..text.find(marker).unwrap()].chars().count();
        json!({"type":"url_citation", "start_index":start,
            "end_index":start + marker.chars().count(), "url":url, "title":title})
    }

    #[test]
    fn native_marker_uses_real_annotation_even_after_multibyte_prose() {
        let marker = "\u{e200}cite\u{e202}turn0search12\u{e201}";
        let text = format!("许可 🦀. {marker}\n\n");
        let annotations = json!([citation(
            &text,
            marker,
            "https://www.apple.com/legal/sla/docs/macOSTahoe.pdf",
            "macOS license"
        )]);
        assert_eq!(
            render_annotated_text(&text, Some(&annotations)),
            "许可 🦀. [macOS license](<https://www.apple.com/legal/sla/docs/macOSTahoe.pdf>)\n\n"
        );
    }

    #[test]
    fn shared_span_preserves_multiple_sources_and_deduplicates() {
        let marker = "\u{e200}cite\u{e202}turn0search1\u{e202}turn0search2\u{e201}";
        let a = citation(marker, marker, "https://a.example", "A");
        let b = citation(marker, marker, "https://b.example", "B");
        assert_eq!(
            render_annotated_text(marker, Some(&json!([a.clone(), b, a]))),
            "[A](<https://a.example>) [B](<https://b.example>)"
        );
    }

    #[test]
    fn ordinary_annotated_prose_is_preserved() {
        let text = "A sourced claim. Next sentence.";
        let annotations = json!([citation(
            text,
            "A sourced claim.",
            "https://a.example",
            "Source"
        )]);
        assert_eq!(
            render_annotated_text(text, Some(&annotations)),
            "A sourced claim. [Source](<https://a.example>) Next sentence."
        );
    }

    #[test]
    fn provider_rendered_markdown_citations_are_not_duplicated() {
        for source in [
            "([rust-lang.org](https://rust-lang.org/tools/install/))",
            "[Install Rust](<https://rust-lang.org/tools/install/>)",
        ] {
            let text = format!("A sourced claim. {source}");
            let annotations = json!([citation(
                &text,
                source,
                "https://rust-lang.org/tools/install/",
                "Install Rust"
            )]);
            assert_eq!(render_annotated_text(&text, Some(&annotations)), text);
        }
    }

    #[test]
    fn missing_or_invalid_metadata_omits_the_marker_without_inventing_a_source() {
        let marker = "\u{e200}cite\u{e202}turn0view0\u{e201}";
        assert_eq!(render_annotated_text(marker, None), "");
        assert_eq!(render_annotated_text(marker, Some(&json!({}))), "");
        for bad in [
            json!({"type":"url_citation", "start_index":0, "end_index":999, "url":"https://a.example"}),
            json!({"type":"url_citation", "start_index":9, "end_index":2, "url":"https://a.example"}),
            citation(marker, marker, "javascript:alert(1)", "Unsafe"),
            citation(marker, marker, "file:///etc/passwd", "Unsafe"),
            citation(marker, marker, "https:example.org", "Malformed"),
            citation(marker, marker, "https:///example.org", "Malformed"),
            citation(marker, marker, "https://a.example/\u{1b}]8", "Unsafe"),
            json!({"type":"file_citation", "start_index":0, "end_index":marker.chars().count(), "url":"https://a.example"}),
            json!({"type":"url_citation", "start_index":0, "end_index":marker.chars().count()}),
        ] {
            assert_eq!(render_annotated_text(marker, Some(&json!([bad]))), "");
        }
    }

    #[test]
    fn only_real_annotations_resolve_when_mixed_with_unavailable_sources() {
        let a = "\u{e200}cite\u{e202}turn0view0\u{e201}";
        let b = "\u{e200}cite\u{e202}turn0search1\u{e201}";
        let text = format!("Claim {a}. Next {b}. Literal `{a}`");
        let annotations = json!([
            citation(&text, "turn0view0", "http://example.org", "Source"),
            citation(
                &text,
                b,
                "data:text/html,%3Cp%3EUntrusted%3C%2Fp%3E",
                "Unsafe"
            ),
        ]);
        assert_eq!(
            render_annotated_text(&text, Some(&annotations)),
            format!("Claim [Source](<http://example.org>). Next. Literal `{a}`")
        );
    }

    #[test]
    fn unresolved_markers_leave_prose_markdown_and_literal_examples_alone() {
        let marker = "\u{e200}cite\u{e202}turn0view0\u{e202}turn1search23\u{e201}";
        let text = format!(
            "中文{marker}字 🦀 {marker}. **a** {marker} b {marker}c {marker}\n\n[link](https://a.example) {marker}"
        );
        assert_eq!(
            render_annotated_text(&text, None),
            "中文字 🦀. **a** b c\n\n[link](https://a.example)"
        );
        let literal = format!(
            "turn0view0 `x {marker}`\n\n~~~rs\nlet x = \"{marker}\";\n~~~\n\n\u{e200}cite\u{e202}not a reference\u{e201} \u{e200}emoji\u{e201}"
        );
        assert_eq!(render_annotated_text(&literal, None), literal);
    }

    #[test]
    fn source_title_and_destination_cannot_inject_markdown() {
        let marker = "\u{e200}cite\u{e202}turn0search12\u{e201}";
        let annotations = json!([citation(
            marker,
            marker,
            "https://a.example/a_(b)?x=<c>",
            "A [title] *bold*\\\nnext"
        )]);
        assert_eq!(
            render_annotated_text(marker, Some(&annotations)),
            "[A \\[title\\] \\*bold\\*\\\\ next](<https://a.example/a_(b)?x=%3Cc%3E>)"
        );
    }

    #[test]
    fn unordered_annotations_are_rendered_in_text_order() {
        let first = "\u{e200}cite\u{e202}turn0search1\u{e201}";
        let second = "\u{e200}cite\u{e202}turn0search2\u{e201}";
        let text = format!("One {first}. Two {second}.");
        assert_eq!(
            render_annotated_text(
                &text,
                Some(&json!([
                    citation(&text, second, "https://b.example", "B"),
                    citation(&text, first, "https://a.example", "A"),
                ]))
            ),
            "One [A](<https://a.example>). Two [B](<https://b.example>)."
        );
    }
}
