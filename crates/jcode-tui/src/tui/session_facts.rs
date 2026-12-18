//! Centralized session "facts" formatting.
//!
//! Several surfaces (info widgets, the overscroll status line, and the compact
//! right-side fact stack) all want to show the same handful of facts: the model,
//! reasoning effort, context usage, the working directory, the provider, and so
//! on. Historically each surface formatted these independently, which led to
//! duplication and inconsistency (raw vs pretty model ids).
//!
//! This module is the single source of truth for compact fact formatting
//! (`pretty_model`, `dir_label`, and related helpers).

/// Render `claude-opus-4-8` as `Opus 4.8`, `gpt-5.5` as `GPT-5.5`, etc. Single
/// source of truth for the human-friendly model name across every compact UI
/// surface. The redundant `Claude ` family prefix is dropped: the provider
/// fact already says Claude/Anthropic, so the model reads as `Fable 5` or
/// `Sonnet 4.5` rather than `Claude Fable 5`.
pub(crate) fn pretty_model(model: &str) -> String {
    let pretty = crate::tui::app::helpers::model_names::pretty_model_display_name(model);
    match pretty.strip_prefix("Claude ") {
        Some(rest) if !rest.trim().is_empty() => rest.to_string(),
        _ => pretty,
    }
}

/// Model label for a status line with a provider fact beside it: configured
/// profile name first, curated family next, picker prettification last. The
/// provider fact already states the vendor, so no extra prefix is added here.
pub(crate) fn status_model(model: &str, provider: Option<&str>) -> String {
    let label = crate::tui::app::helpers::model_names::model_display_name(model, provider);
    match label.strip_prefix("Claude ") {
        Some(rest) if !rest.trim().is_empty() => rest.to_string(),
        _ => label,
    }
}

/// Home-relative directory label, e.g. `/home/me/jcode` -> `~/jcode`. Does not
/// shorten intermediate path segments.
pub(crate) fn dir_label(path: &str) -> String {
    let trimmed = path.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return "/".to_string();
    }
    if let Some(home) = jcode_env::var_os("HOME") {
        let home = home.to_string_lossy();
        if !home.is_empty() && (trimmed == home || trimmed.starts_with(&format!("{home}/"))) {
            let rest = &trimmed[home.len()..];
            return if rest.is_empty() {
                "~".to_string()
            } else {
                format!("~{rest}")
            };
        }
    }
    trimmed.to_string()
}

/// Compact home-relative directory label that elides intermediate segments,
/// e.g. `/home/me/a/b/c` -> `…/b/c` and `~/a/b/c` -> `~/…/c`. Used where space
/// is tight (status line, overscroll, compact fact stack).
pub(crate) fn dir_label_short(path: &str) -> Option<String> {
    let trimmed = path.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let display = dir_label(trimmed);
    let segs: Vec<&str> = display.split('/').filter(|s| !s.is_empty()).collect();
    let short = if display.starts_with('~') {
        if segs.len() <= 2 {
            display.clone()
        } else {
            format!("~/…/{}", segs[segs.len() - 1])
        }
    } else if segs.len() <= 2 {
        format!("/{}", segs.join("/"))
    } else {
        format!("…/{}/{}", segs[segs.len() - 2], segs[segs.len() - 1])
    };
    Some(short)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pretty_model_drops_redundant_claude_prefix() {
        assert_eq!(pretty_model("claude-opus-4-8"), "Opus 4.8");
        assert_eq!(pretty_model("claude-sonnet-4-5"), "Sonnet 4.5");
        assert_eq!(pretty_model("claude-fable-5"), "Fable 5");
        // Non-Claude ids are untouched.
        assert_eq!(pretty_model("gpt-5.5"), "GPT-5.5");
        assert_eq!(pretty_model("gemini-2.5-pro"), "Gemini 2.5 Pro");
    }

    #[test]
    fn status_model_reads_routing_ids_as_names() {
        // Gateway routing ids carry deployment paths; the status line must not
        // print them verbatim when a readable name exists.
        assert_eq!(
            status_model(
                "fireworks_revolut-non-coding/accounts/revolut-non-coding/deployments/flash-2",
                None
            ),
            "Flash 2"
        );
        assert_eq!(
            status_model("together_ai/revolut-ltd/large-1", None),
            "Large 1"
        );
        // Known families keep their curated spelling.
        assert_eq!(status_model("claude-opus-4-8", None), "Opus 4.8");
        assert_eq!(status_model("gpt-5.1-codex-max", None), "GPT-5.1 Codex Max");
    }

    #[test]
    fn dir_label_is_home_relative() {
        // Avoid depending on the real HOME by checking the non-home branch and
        // the trailing-slash normalization.
        assert_eq!(dir_label("/var/log/"), "/var/log");
        assert_eq!(dir_label("/"), "/");
        assert_eq!(dir_label("   "), "/");
    }

    #[test]
    fn dir_label_short_elides_middle_segments() {
        assert_eq!(dir_label_short("/a/b"), Some("/a/b".to_string()));
        assert_eq!(dir_label_short("/a/b/c/d"), Some("…/c/d".to_string()));
        assert_eq!(dir_label_short(""), None);
    }
}
