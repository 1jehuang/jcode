use super::*;
use clap::ValueEnum;
use std::collections::HashSet;

#[test]
fn parse_login_provider_selection_supports_skip_and_names() {
    let providers = provider_catalog::cli_login_providers();

    assert!(
        parse_login_provider_selection_input("", &providers)
            .unwrap()
            .is_none()
    );
    assert!(
        parse_login_provider_selection_input("skip", &providers)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        parse_login_provider_selection_input("claude", &providers)
            .unwrap()
            .map(|provider| provider.id),
        Some("claude")
    );
    let first_provider = providers[0].id;
    assert_eq!(
        parse_login_provider_selection_input("1", &providers)
            .unwrap()
            .map(|provider| provider.id),
        Some(first_provider)
    );
    assert!(parse_login_provider_selection_input("not-a-provider", &providers).is_err());
}

#[test]
fn login_provider_menu_shows_autodetected_auth_and_skip() {
    let providers = vec![
        provider_catalog::CLAUDE_LOGIN_PROVIDER,
        provider_catalog::OPENAI_LOGIN_PROVIDER,
    ];
    let status = auth::AuthStatus {
        anthropic: auth::ProviderAuth {
            state: auth::AuthState::Available,
            has_oauth: true,
            oauth_state: auth::AuthState::Available,
            has_api_key: false,
        },
        ..Default::default()
    };

    let menu = render_login_provider_selection_menu("Choose a provider:", &providers, &status);
    assert!(menu.contains("Autodetected auth:"));
    assert!(menu.contains("Anthropic/Claude: configured: OAuth"));
    assert!(menu.contains("[configured"));
    assert!(menu.contains("[not configured"));
    assert!(menu.contains("Skip: press Enter"));
}

#[test]
fn choice_for_login_provider_round_trips_core_targets() {
    assert_eq!(
        choice_for_login_provider(provider_catalog::JCODE_LOGIN_PROVIDER),
        Some(ProviderChoice::Jcode)
    );
    assert_eq!(
        choice_for_login_provider(provider_catalog::OPENROUTER_LOGIN_PROVIDER),
        Some(ProviderChoice::Openrouter)
    );
    assert_eq!(
        choice_for_login_provider(provider_catalog::ANTHROPIC_API_LOGIN_PROVIDER),
        Some(ProviderChoice::AnthropicApi)
    );
    assert_eq!(
        choice_for_login_provider(provider_catalog::AZURE_LOGIN_PROVIDER),
        Some(ProviderChoice::Azure)
    );
    assert_eq!(
        choice_for_login_provider(provider_catalog::CURSOR_LOGIN_PROVIDER),
        Some(ProviderChoice::Cursor)
    );
    assert_eq!(
        choice_for_login_provider(provider_catalog::AUTO_IMPORT_LOGIN_PROVIDER),
        None
    );
}

#[test]
fn choice_for_login_provider_round_trips_openai_compatible_profiles() {
    assert_eq!(
        choice_for_login_provider(provider_catalog::OPENCODE_LOGIN_PROVIDER),
        Some(ProviderChoice::Opencode)
    );
    assert_eq!(
        choice_for_login_provider(provider_catalog::LMSTUDIO_LOGIN_PROVIDER),
        Some(ProviderChoice::Lmstudio)
    );
    assert_eq!(
        choice_for_login_provider(provider_catalog::OPENAI_COMPAT_LOGIN_PROVIDER),
        Some(ProviderChoice::OpenaiCompatible)
    );
    assert_eq!(
        choice_for_login_provider(provider_catalog::MUSE_SUBSCRIPTION_LOGIN_PROVIDER),
        Some(ProviderChoice::MuseSubscription)
    );
    assert_eq!(
        login_provider_for_choice(&ProviderChoice::MuseSubscription).map(|p| p.id),
        Some("muse-subscription")
    );
}

#[test]
fn rapid_mlx_provider_choice_round_trips() {
    let choice = ProviderChoice::RapidMlx;
    assert_eq!(choice.as_arg_value(), "rapid-mlx");
    assert_eq!(ProviderChoice::from_str("rapid-mlx", false), Ok(choice));
    assert_eq!(ProviderChoice::from_str("rapidmlx", false), Ok(choice));
    assert_eq!(
        choice_for_login_provider(provider_catalog::RAPIDMLX_LOGIN_PROVIDER),
        Some(choice)
    );
}

#[test]
fn login_provider_choice_table_round_trips_catalog_providers() {
    let mut seen_choices = HashSet::new();
    let mut reverse_mapped_provider_ids = HashSet::new();

    for (choice, provider) in login_provider_choice_mappings() {
        assert!(
            seen_choices.insert(choice.as_arg_value()),
            "duplicate provider choice mapping for {}",
            choice.as_arg_value()
        );
        assert_eq!(
            login_provider_for_choice(choice).map(|candidate| candidate.id),
            Some(provider.id),
            "choice {} should resolve to {}",
            choice.as_arg_value(),
            provider.id
        );

        if reverse_mapped_provider_ids.insert(provider.id) {
            assert_eq!(
                choice_for_login_provider(*provider),
                Some(*choice),
                "provider {} should reverse-map to {}",
                provider.id,
                choice.as_arg_value()
            );
        }
    }

    for provider in provider_catalog::login_providers() {
        if matches!(
            provider.target,
            provider_catalog::LoginProviderTarget::AutoImport
        ) {
            assert_eq!(choice_for_login_provider(*provider), None);
        } else {
            assert!(
                reverse_mapped_provider_ids.contains(provider.id),
                "provider {} is in the catalog but not the CLI choice table",
                provider.id
            );
        }
    }
}

#[test]
fn auth_integration_registry_matches_cli_choice_runtime_wiring() {
    for provider in provider_catalog::login_providers() {
        let integration = crate::auth::integration::auth_provider_integration(provider.id)
            .expect("catalog provider should have integration metadata");
        assert_eq!(integration.descriptor, *provider);

        if !matches!(
            provider.target,
            provider_catalog::LoginProviderTarget::AutoImport
        ) {
            assert!(
                choice_for_login_provider(*provider).is_some(),
                "provider {} is missing a CLI choice mapping",
                provider.id
            );
        }

        let status = auth::AuthStatus::default();
        let assessment = status.assessment_for_provider(*provider);
        assert!(
            !assessment.method_detail.is_empty(),
            "provider {} should have non-empty auth status method detail",
            provider.id
        );
    }
}
