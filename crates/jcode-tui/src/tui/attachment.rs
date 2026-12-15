//! The wire `images` list holds both images and videos. Composer markers use
//! one-based positions in that list, not separate per-kind counters.
use regex::Regex;
use std::sync::LazyLock;

pub(super) static MARKER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[(image|video) ([0-9]+)\]").expect("valid attachment marker pattern")
});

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
    MARKER
        .replace_all(text, |captures: &regex::Captures<'_>| {
            let kind = &captures[1];
            captures[2]
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|index| number(kind, index))
                .map(|n| format!("[{kind} {n}]"))
                .unwrap_or_else(|| captures[0].to_string())
        })
        .into_owned()
}
