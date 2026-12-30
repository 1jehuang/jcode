use super::*;

#[test]
fn undated_profile_catalog_only_promotes_numeric_siblings() {
    use jcode_provider_openrouter::ModelInfo;
    for (id, old, new) in [
        ("zai", "glm-4.9", "GLM-4.10"),
        ("minimax", "MiniMax-M3.9", "minimax-m3.11"),
        ("moonshotai", "kimi-k2.9", "kimi-k3"),
        ("baseten", "zai-org/GLM-4.8", "zai-org/glm-4.10"),
    ] {
        let mut catalog = [
            old,
            new,
            "glm-999-fast",
            "glm-20261224",
            "glm-99..1",
            "glm-99.",
            "vendor/GLM-88",
            "other-99",
            "glm-999-mini",
        ]
        .map(|id| ModelInfo {
            id: id.into(),
            ..Default::default()
        });
        for _ in 0..2 {
            assert_eq!(
                preferred_profile_catalog_model(id, &catalog).as_deref(),
                Some(new),
                "{id}"
            );
            catalog.reverse();
        }
        // Missing or tied dates can be resolved numerically. A contrary
        // release timestamp is authoritative, even for the larger number.
        for (new_date, expected) in [
            (None, new),
            (Some(1_700_000_000), new),
            (Some(1_600_000_000), old),
            (Some(1_800_000_000), new),
        ] {
            catalog[0].created = Some(1_700_000_000);
            catalog[1].created = new_date;
            for _ in 0..2 {
                assert_eq!(
                    preferred_profile_catalog_model(id, &catalog).as_deref(),
                    Some(expected),
                    "{id}, {new_date:?}"
                );
                catalog.reverse();
            }
        }
        for excluded in ["openai-compatible", "muse-subscription", "local-profile"] {
            assert_eq!(preferred_profile_catalog_model(excluded, &catalog), None);
        }
    }
}

#[test]
fn quality_tier_ranks_flagship_above_bare_above_cheap() {
    // Flagship-marked ids (max/pro/opus/coder/large/huge-param) -> tier 2.
    assert_eq!(openai_compatible_model_quality_tier("qwen3-max"), 2);
    assert_eq!(openai_compatible_model_quality_tier("claude-opus-4-8"), 2);
    assert_eq!(openai_compatible_model_quality_tier("qwen3-coder-480b"), 2);
    assert_eq!(openai_compatible_model_quality_tier("glm-4.6-pro"), 2);
    assert_eq!(
        openai_compatible_model_quality_tier("llama-3.1-405b-instruct"),
        2
    );

    // Bare frontier ids (no tier marker) -> tier 1.
    assert_eq!(openai_compatible_model_quality_tier("gpt-5.5"), 1);
    assert_eq!(openai_compatible_model_quality_tier("minimax-m2.7"), 1);
    assert_eq!(openai_compatible_model_quality_tier("kimi-k2.5"), 1);
    assert_eq!(openai_compatible_model_quality_tier("glm-4.6"), 1);

    // Cheap/small/fast-marked ids -> tier 0.
    assert_eq!(openai_compatible_model_quality_tier("gpt-5.5-mini"), 0);
    assert_eq!(openai_compatible_model_quality_tier("deepseek-v4-flash"), 0);
    assert_eq!(openai_compatible_model_quality_tier("glm-4.6-air"), 0);
    assert_eq!(
        openai_compatible_model_quality_tier("llama-3.1-8b-instant"),
        0
    );
    assert_eq!(openai_compatible_model_quality_tier("claude-haiku-4-5"), 0);

    // Brand names that merely *contain* a marker substring must NOT trip the
    // whole-token matcher: `minimax` is not `mini`/`max`.
    assert_eq!(openai_compatible_model_quality_tier("minimax-m2.7"), 1);

    // Flagship marker beats a co-occurring size token.
    assert_eq!(
        openai_compatible_model_quality_tier("qwen3-coder-30b-a3b"),
        2
    );
}

#[test]
fn newest_release_picker_prefers_strongest_tier_over_newest_cheap() {
    use jcode_provider_openrouter::ModelInfo;
    let _lock = crate::storage::lock_test_env();
    let _env = EnvGuard::save(&["JCODE_HOME"]);
    let temp = tempfile::tempdir().expect("tempdir");
    crate::env::set_var("JCODE_HOME", temp.path());

    let mk = |id: &str, created: u64| ModelInfo {
        id: id.to_string(),
        name: String::new(),
        context_length: None,
        pricing: Default::default(),
        created: Some(created),
        ..Default::default()
    };

    // A heterogeneous proxy catalog (like OpenCode Zen): the NEWEST model is a
    // cheap `*-flash`, but a slightly older flagship-marked model exists. The
    // picker must choose the flagship, not the newest-cheap.
    jcode_provider_openrouter::save_disk_cache_with_source_for_namespace(
        "deepseek",
        &[
            mk("deepseek-v4-flash", 1_900_000_000), // newest, but cheap tier
            mk("deepseek-v4", 1_850_000_000),       // bare frontier
            mk("deepseek-v4-coder", 1_800_000_000), // flagship tier, oldest
        ],
        Some("https://api.deepseek.com"),
    );

    assert_eq!(
        newest_released_model_for_openai_compatible_profile("deepseek").as_deref(),
        Some("deepseek-v4-coder"),
        "a flagship-marked model must win over a newer cheap/flash sibling"
    );
}

/// The default-model ranking is memoized per catalog content (each provider
/// fork resolves it). A rewritten catalog must take effect immediately, even
/// within the same second, and repeated calls must keep returning the answer.
#[test]
fn newest_release_picker_memo_follows_catalog_changes() {
    use jcode_provider_openrouter::ModelInfo;
    let _lock = crate::storage::lock_test_env();
    let _env = EnvGuard::save(&["JCODE_HOME"]);
    let temp = tempfile::tempdir().expect("tempdir");
    crate::env::set_var("JCODE_HOME", temp.path());

    let mk = |id: &str, created: u64| ModelInfo {
        id: id.to_string(),
        name: String::new(),
        context_length: None,
        pricing: Default::default(),
        created: Some(created),
        ..Default::default()
    };
    let save = |models: &[ModelInfo]| {
        jcode_provider_openrouter::save_disk_cache_with_source_for_namespace(
            "deepseek",
            models,
            Some("https://api.deepseek.com"),
        )
    };

    save(&[
        mk("deepseek-v3", 1_700_000_000),
        mk("deepseek-v4", 1_900_000_000),
    ]);
    for _ in 0..3 {
        assert_eq!(
            newest_released_model_for_openai_compatible_profile("deepseek").as_deref(),
            Some("deepseek-v4")
        );
    }

    save(&[
        mk("deepseek-v4", 1_900_000_000),
        mk("deepseek-v5", 1_950_000_000),
    ]);
    assert_eq!(
        newest_released_model_for_openai_compatible_profile("deepseek").as_deref(),
        Some("deepseek-v5"),
        "a newer catalog must not be answered from the old memo entry"
    );
}

#[test]
fn newest_release_picker_uses_recency_within_a_tier() {
    use jcode_provider_openrouter::ModelInfo;
    let _lock = crate::storage::lock_test_env();
    let _env = EnvGuard::save(&["JCODE_HOME"]);
    let temp = tempfile::tempdir().expect("tempdir");
    crate::env::set_var("JCODE_HOME", temp.path());

    let mk = |id: &str, created: u64| ModelInfo {
        id: id.to_string(),
        name: String::new(),
        context_length: None,
        pricing: Default::default(),
        created: Some(created),
        ..Default::default()
    };

    // All same (bare frontier) tier: recency decides.
    jcode_provider_openrouter::save_disk_cache_with_source_for_namespace(
        "deepseek",
        &[
            mk("deepseek-v3", 1_700_000_000),
            mk("deepseek-v4", 1_900_000_000), // newest within the same tier
            mk("deepseek-v3.1", 1_800_000_000),
        ],
        Some("https://api.deepseek.com"),
    );

    assert_eq!(
        newest_released_model_for_openai_compatible_profile("deepseek").as_deref(),
        Some("deepseek-v4"),
        "within one quality tier the newest release should win"
    );
}
