// Independent expected labels: versions are fixed by the generated test data,
// never computed using the production parser or comparison implementation.
struct Candidate {
    id: String,
    release: Option<u16>,
}
fn verify_catalog(provider: &str, pool: &[Candidate], catalog: &[usize]) {
    let models: Vec<&str> = catalog.iter().map(|i| pool[*i].id.as_str()).collect();
    let expected = catalog.iter().filter_map(|i| pool[*i].release).max();
    if let Some(expected) = expected {
        let selected = ranked_flagship_for_provider(provider, &models)
            .unwrap_or_else(|| panic!("no selection for {provider}: {models:?}"));
        assert!(
            catalog
                .iter()
                .any(|i| pool[*i].id == selected && pool[*i].release == Some(expected)),
            "outdated or ineligible winner {selected} for {provider}: {models:?}, expected release {expected}"
        );
    }
}
fn main() {
    // This assertion is deliberately first so the negative control must reach
    // the known production bug rather than fail on compilation/infrastructure.
    assert_eq!(
        ranked_flagship_for_provider("openai", &["gpt-5.6-sol", "gpt-70-astra"]).as_deref(),
        Some("gpt-70-astra"),
        "NAMED_PROFILE_REGRESSION"
    );
    let mut checked: u64 = 0;
    // A newly bundled release is still newer than the previous default.
    // Testing only unlisted future IDs missed this failure in production.
    for (provider, old, new) in [
        ("claude", "claude-opus-5-5", "claude-opus-5-6"),
        ("claude-api", "claude-opus-5-5", "claude-opus-5-6"),
        (
            "openrouter",
            "anthropic/claude-opus-5.5",
            "anthropic/claude-opus-5.6",
        ),
        ("copilot", "claude-opus-5.5", "claude-opus-5.6"),
        ("openai", "gpt-6.1-sol", "gpt-6.3-astra"),
        ("openai-api", "gpt-6.1-sol", "gpt-6.3-astra"),
        ("openai", "gpt-6.1-sol", "gpt-6.2-futureprofile-2026-12-21"),
        ("openai", "gpt-5.6-pro", "gpt-5.5"),
        ("openai-api", "gpt-5.3-codex", "gpt-5.2"),
        ("claude", "claude-fable-5", "claude-opus-5-4"),
        ("cursor", "composer-2.5", "composer-2.10"),
        ("grok-build", "grok-4.6", "grok-4.10"),
        ("grok-build", "grok-build:grok-4.6", "grok-build:grok-4.10"),
        ("xai", "grok-code-fast-1", "grok-4.10"),
        ("gemini", "gemini-3.1-pro", "gemini-3.10-pro-preview"),
        ("gemini-api", "gemini-42-flash", "gemini-3.10-pro-preview"),
        ("antigravity", "gemini-4-neon-high", "gemini-5-neon-low"),
    ] {
        for models in [[old, new], [new, old]] {
            assert_eq!(
                ranked_flagship_for_provider(provider, &models).as_deref(),
                Some(new),
                "BUNDLED_RELEASE_REGRESSION {provider}: {models:?}"
            );
            checked += 1;
        }
    }
    for (providers, prefix, suffixes) in [
        (
            &[
                "openai",
                "openai-api",
                "azure-openai",
                "copilot",
                "cursor",
                "openrouter",
            ][..],
            "gpt",
            &["", "-astra", "-futureprofile"][..],
        ),
        (
            &["claude", "claude-api", "bedrock"][..],
            "claude-opus",
            &[""][..],
        ),
    ] {
        let mut pool = Vec::new();
        for version in 70..=72 {
            for suffix in suffixes {
                for wrap in 0..3 {
                    let bare = format!("{prefix}-{version}{suffix}");
                    let id = match wrap {
                        0 => bare,
                        1 => format!("vendor/{bare}"),
                        // Copilot rejects [1m] regardless of model quality.
                        _ if prefix == "gpt" => format!(" {} ", bare.to_ascii_uppercase()),
                        _ => format!(" {}[1m] ", bare.to_ascii_uppercase()),
                    };
                    pool.push(Candidate {
                        id,
                        release: Some(version),
                    });
                }
            }
        }
        // Every tier word is independently checked at a newer version. Such
        // candidates cannot outrank a known eligible release, in either order.
        for tier in NON_FLAGSHIP_TIER_WORDS {
            for provider in providers {
                for suffix in [format!("-{tier}"), format!("-futureprofile-{tier}")] {
                    let ids = [
                        format!("{prefix}-70{}", suffixes.last().unwrap()),
                        format!("{prefix}-99{suffix}"),
                    ];
                    for order in [[0, 1], [1, 0]] {
                        let refs = order.map(|i| ids[i].as_str());
                        assert_eq!(
                            ranked_flagship_for_provider(provider, &refs).as_deref(),
                            Some(ids[0].as_str()),
                            "tier promoted: {provider} {refs:?}"
                        );
                        checked += 1;
                    }
                }
            }
        }
        // Include older curated and unknown cheap entries as distractors.
        pool.push(Candidate {
            id: if prefix == "gpt" {
                provider::ALL_OPENAI_MODELS[0]
            } else {
                "claude-opus-4-8"
            }
            .to_string(),
            release: None,
        });
        pool.push(Candidate {
            id: format!("{prefix}-99-mini"),
            release: None,
        });
        for provider in providers {
            // All ordered catalogs of length 1..=3, repetitions included.
            for a in 0..pool.len() {
                verify_catalog(provider, &pool, &[a]);
                checked += 1;
                for b in 0..pool.len() {
                    verify_catalog(provider, &pool, &[a, b]);
                    checked += 1;
                    for c in 0..pool.len() {
                        verify_catalog(provider, &pool, &[a, b, c]);
                        checked += 1;
                    }
                }
            }
        }
    }
    println!("PASS: {checked} ordered catalog/tier checks against production ranking");
}
