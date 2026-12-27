use super::*;

/// Parse a model id into a [`FrontierModel`] if it is a clean flagship id for one
/// of `families`. Returns `None` for non-matching families, ids with a
/// non-flagship tier word, or ids without a parseable version.
fn parse_frontier_model(model: &str, families: &[FrontierFamily]) -> Option<FrontierModel> {
    let normalized = normalize_model_for_preference(model);
    // Try matching families from longest prefix first so `claude-opus` beats a
    // hypothetical `claude`, while families sharing a prefix (e.g. Gemini Neon
    // and Gemini Pro) can each test their flagship token.
    let mut matching: Vec<&FrontierFamily> = families
        .iter()
        .filter(|fam| normalized.starts_with(fam.prefix))
        .collect();
    matching.sort_by(|a, b| b.prefix.len().cmp(&a.prefix.len()));
    for family in matching {
        if let Some(version) = parse_frontier_version_for_family(&normalized, *family, false) {
            return Some(FrontierModel {
                family: family.prefix.to_string(),
                version,
            });
        }
    }
    None
}

#[test]
fn specialized_gpt_suffixes_are_not_new_general_release_profiles() {
    let candidates = [
        "gpt-99-code",
        "gpt-100-coder",
        "gpt-101-embedding",
        "gpt-102-moderation",
        "gpt-72.2-aurora",
        "gpt-6.3-astra",
    ];
    for provider in [
        "openai",
        "openai-api",
        "azure-openai",
        "copilot",
        "openrouter",
    ] {
        assert_eq!(
            preferred_model_for_provider(provider, &candidates).as_deref(),
            Some("gpt-72.2-aurora"),
            "{provider}"
        );
    }
}

#[test]
fn frontier_version_parsing_and_compare() {
    let fams = &[
        FrontierFamily {
            prefix: "claude-opus",
            flagship_token: None,
        },
        FrontierFamily {
            prefix: "gpt",
            flagship_token: None,
        },
    ];
    for malformed in [
        "gpt-invalid",
        "gpt-+42",
        "gpt-18446744073709551616",
        "gpt-5-18446744073709551616",
    ] {
        assert!(model_routing_policy::parse_gpt_frontier_version(malformed).is_none());
    }
    for malformed in ["claude-opus99", "claude-opus-+99", "claude-opus-99--2"] {
        assert!(
            parse_frontier_model(malformed, fams).is_none(),
            "{malformed}"
        );
    }
    // Clean flagship ids parse with a version vector.
    let opus = parse_frontier_model("claude-opus-4-8", fams).expect("opus parses");
    assert_eq!(opus.family, "claude-opus");
    assert_eq!(opus.version, vec![4, 8]);
    let gpt = parse_frontier_model("gpt-5.5", fams).expect("gpt parses");
    assert_eq!(gpt.family, "gpt");
    assert_eq!(gpt.version, vec![5, 5]);
    // Dated id parses on the canonical base.
    assert_eq!(
        parse_frontier_model("claude-opus-4-9-20260101", fams)
            .expect("dated opus parses")
            .version,
        vec![4, 9]
    );
    // Specialized/cheap tiers and other families are rejected.
    assert!(parse_frontier_model("claude-haiku-5", fams).is_none());
    assert!(parse_frontier_model("gpt-6-mini", fams).is_none());
    assert!(parse_frontier_model("gpt-5-codex", fams).is_none());
    assert!(parse_frontier_model("claude-sonnet-5", fams).is_none());
    // Version comparison is component-wise with zero-padding.
    assert_eq!(version_cmp(&[4, 8], &[4, 9]), std::cmp::Ordering::Less);
    assert_eq!(version_cmp(&[5], &[5, 1]), std::cmp::Ordering::Less);
    assert_eq!(version_cmp(&[6], &[5, 9]), std::cmp::Ordering::Greater);
    assert_eq!(version_cmp(&[5, 5], &[5, 5]), std::cmp::Ordering::Equal);

    // Bedrock vendor-prefixed/versioned ids normalize to the bare Claude
    // family and parse as flagship.
    let bedrock = parse_frontier_model(
        "us.anthropic.claude-opus-4-20250514-v1:0",
        &[FrontierFamily {
            prefix: "claude-opus",
            flagship_token: None,
        }],
    )
    .expect("bedrock opus parses");
    assert_eq!(bedrock.version, vec![4]);

    // Gemini flagship token: `pro` is required and `flash`/`lite` are rejected.
    let gem_fams = &[FrontierFamily {
        prefix: "gemini",
        flagship_token: Some("pro"),
    }];
    let gpro = parse_frontier_model("gemini-3-pro-preview", gem_fams).expect("gemini pro");
    assert_eq!(gpro.family, "gemini");
    assert_eq!(gpro.version, vec![3]);
    assert_eq!(
        parse_frontier_model("gemini-3.1-pro", gem_fams)
            .expect("gemini 3.1 pro")
            .version,
        vec![3, 1]
    );
    assert!(
        parse_frontier_model("gemini-3-flash", gem_fams).is_none(),
        "gemini flash is the cheap tier and must not be a frontier flagship"
    );
    assert!(
        parse_frontier_model("gemini-2.5-flash-lite", gem_fams).is_none(),
        "gemini flash-lite must be rejected"
    );
}

#[test]
fn normalize_model_for_preference_strips_hosted_prefixes_and_suffixes() {
    assert_eq!(
        normalize_model_for_preference("us.anthropic.claude-opus-4-20250514-v1:0"),
        "claude-opus-4"
    );
    assert_eq!(
        normalize_model_for_preference("anthropic.claude-3-5-sonnet-20241022-v2:0"),
        "claude-3-5-sonnet"
    );
    assert_eq!(
        normalize_model_for_preference("models/gemini-3-pro-preview"),
        "gemini-3-pro"
    );
    assert_eq!(
        normalize_model_for_preference("accounts/fireworks/models/qwen3-coder"),
        "qwen3-coder"
    );
    // Non-hosted ids are unchanged apart from canonicalization.
    assert_eq!(
        normalize_model_for_preference("claude-haiku-4-5-20251001"),
        "claude-haiku-4-5"
    );
    assert_eq!(normalize_model_for_preference("gpt-5.5"), "gpt-5.5");
}
