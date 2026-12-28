//! Shared layout for remote and local Apple notification previews.

use crate::output_style::grapheme_is_emoji;
use unicode_segmentation::UnicodeSegmentation;

// The push API bounds each field independently, in Unicode scalar values.
const LINE_LIMIT: usize = 120;

pub fn duration_label(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => match secs % 60 {
            0 => format!("{}m", secs / 60),
            s => format!("{}m {s}s", secs / 60),
        },
        _ => format!("{}h {}m", secs / 3600, (secs % 3600) / 60),
    }
}

/// Reserve the time suffix even if the session name needs to be shortened.
pub fn title(name: &str, elapsed_secs: Option<u64>) -> String {
    let suffix = match elapsed_secs {
        Some(secs) => format!(" · {}", duration_label(secs)),
        None => String::new(),
    };
    let name: String = name
        .graphemes(true)
        .filter(|g| !grapheme_is_emoji(g))
        .collect();
    let name = line(&name, LINE_LIMIT - suffix.chars().count());
    let name = if name.is_empty() { "jcode" } else { &name };
    format!("{name}{suffix}")
}

/// The reply belongs in the separate body field, never in this line's budget.
pub fn subtitle(todos: Option<(u32, u32)>, prompt: &str) -> Option<String> {
    let prefix = match todos {
        Some((done, total)) if total > 0 => format!("{}/{total} ", done.min(total)),
        _ => String::new(),
    };
    let prompt = line(prompt, LINE_LIMIT - prefix.len());
    let subtitle = format!("{prefix}{prompt}");
    let subtitle = subtitle.trim_end();
    (!subtitle.is_empty()).then(|| subtitle.to_owned())
}

fn line(text: &str, limit: usize) -> String {
    let mut out = String::new();
    let mut remaining = limit;
    for word in text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|s| !s.is_empty())
    {
        if !out.is_empty() && remaining > 0 {
            out.push(' ');
            remaining -= 1;
        }
        for grapheme in word.graphemes(true) {
            let size = grapheme.chars().count();
            if size > remaining {
                if remaining == 0 {
                    out.truncate(out.grapheme_indices(true).next_back().map_or(0, |(i, _)| i));
                }
                return format!("{}…", out.trim_end());
            }
            out.push_str(grapheme);
            remaining -= size;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_has_only_the_session_time_count_and_prompt() {
        assert_eq!(title("👩🏽‍💻 Fix\nlogin ✅", Some(252)), "Fix login · 4m 12s");
        assert_eq!(
            subtitle(Some((3, 4)), "  Retry\n the\t login ").as_deref(),
            Some("3/4 Retry the login")
        );
        assert_eq!(title("🇺🇸", Some(60)), "jcode · 1m");
        assert_eq!(title("Session 42", None), "Session 42");
        assert_eq!(subtitle(Some((1, 0)), "Hi").as_deref(), Some("Hi"));
        assert_eq!(subtitle(Some((2, 8)), "").as_deref(), Some("2/8"));
        assert_eq!(subtitle(None, "\n "), None);
    }

    #[test]
    fn long_lines_preserve_counts_duration_and_whole_graphemes() {
        let title = title(&"界".repeat(200), Some(3720));
        assert_eq!(title.chars().count(), LINE_LIMIT);
        assert!(title.ends_with("… · 1h 2m"));
        let subtitle = subtitle(Some((12, 100)), &"a\u{301}".repeat(100)).unwrap();
        assert!(subtitle.starts_with("12/100 "));
        assert!(subtitle.ends_with("a\u{301}…"));
        assert!(subtitle.chars().count() <= LINE_LIMIT);
    }
}
