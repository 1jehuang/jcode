//! The wire `images` list holds both images and videos. Composer markers use
//! one-based positions in that list, not separate per-kind counters.
use regex::{Captures, Regex};
use std::sync::LazyLock;

pub(super) struct MarkerPattern(Option<Regex>);

pub(super) static MARKER: LazyLock<MarkerPattern> = LazyLock::new(|| {
    MarkerPattern(match Regex::new(r"\[(image|video) ([0-9]+)\]") {
        Ok(pattern) => Some(pattern),
        Err(error) => {
            crate::logging::warn(&format!("Attachment marker matching disabled: {error}"));
            None
        }
    })
});

impl MarkerPattern {
    pub(super) fn captures<'a>(&self, text: &'a str) -> Option<Captures<'a>> {
        self.0.as_ref()?.captures(text)
    }

    pub(super) fn captures_iter<'a>(&'a self, text: &'a str) -> impl Iterator<Item = Captures<'a>> {
        self.0
            .iter()
            .flat_map(move |pattern| pattern.captures_iter(text))
    }
}

pub(super) fn kind(media_type: &str) -> &'static str {
    if media_type.starts_with("video/") {
        "video"
    } else {
        "image"
    }
}

pub(super) fn marker(media_type: &str, number: usize) -> String {
    format!("[{} {number}]", kind(media_type))
}

pub(super) fn summary<'a>(types: impl Iterator<Item = &'a str>, files: usize) -> String {
    let (mut images, mut videos) = (0, 0);
    for media_type in types {
        if kind(media_type) == "video" {
            videos += 1;
        } else {
            images += 1;
        }
    }
    [(images, "image"), (videos, "video"), (files, "file")]
        .into_iter()
        .filter(|(n, _)| *n != 0)
        .map(|(n, kind)| format!("{n} {kind}{}", if n == 1 { "" } else { "s" }))
        .collect::<Vec<_>>()
        .join(" and ")
}

/// Rewrite indices in one pass so a swap or an offset cannot remap a marker
/// twice. The lookup takes a zero-based slot and returns a one-based number.
pub(super) fn remap(text: &str, number: impl Fn(&str, usize) -> Option<usize>) -> String {
    let Some(pattern) = &MARKER.0 else {
        return text.to_owned();
    };
    pattern
        .replace_all(text, |captures: &Captures<'_>| {
            let kind = &captures[1];
            let Ok(n) = captures[2].parse::<usize>() else {
                return captures[0].to_owned();
            };
            n.checked_sub(1)
                .and_then(|index| number(kind, index))
                .map(|n| format!("[{kind} {n}]"))
                .unwrap_or_else(|| captures[0].to_string())
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_marker_remap_preserves_invalid_numbers_and_swaps_once() {
        let overflow = format!("[video {}0]", usize::MAX);
        let input = format!("🎬 [image 1] [video 2] [video 0] {overflow} [image 9]");
        assert_eq!(
            remap(&input, |kind, index| match (kind, index) {
                ("image", 0) => Some(2),
                ("video", 1) => Some(1),
                _ => None,
            }),
            format!("🎬 [image 2] [video 1] [video 0] {overflow} [image 9]")
        );
    }
}
