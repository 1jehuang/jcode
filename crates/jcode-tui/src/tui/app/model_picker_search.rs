//! Name relevance outranks usage and incidental connection metadata matches.

/// Higher values sort first. Fuzzy matching still decides whether a row matches,
/// so typo tolerance and multi-token connection searches remain available.
pub(super) fn name_match_tier(query: &str, name: &str) -> u8 {
    let normalize = |s: &str| {
        s.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let query = normalize(query);
    let name = normalize(name);
    if query.is_empty() {
        return 0;
    }
    if name == query {
        4
    } else if name.starts_with(&query) {
        3
    } else if name.contains(&query) {
        2
    } else if query.split_whitespace().all(|term| name.contains(term)) {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_model_matches_outrank_incidental_fuzzy_matches() {
        assert!(
            name_match_tier("astra", "gpt-6-astra")
                > name_match_tier("astra", "gpt-realtime-translate")
        );
        assert!(
            name_match_tier("astra", "gpt-6-astra")
                > name_match_tier("astra", "anthropic/claude-sonnet-4")
        );
    }

    #[test]
    fn exact_then_prefix_then_substring_then_reordered_tokens() {
        assert_eq!(name_match_tier("GPT 6 Astra", "gpt-6-astra"), 4);
        assert_eq!(name_match_tier("gpt-6", "gpt-6-astra"), 3);
        assert_eq!(name_match_tier("astra", "gpt-6-astra"), 2);
        assert_eq!(name_match_tier("astra gpt", "gpt-6-astra"), 1);
        assert_eq!(name_match_tier("openai astra", "gpt-6-astra"), 0);
        assert_eq!(name_match_tier("codxe", "gpt-5-codex"), 0);
        assert_eq!(name_match_tier("   ", "gpt-6-astra"), 0);
    }
}
