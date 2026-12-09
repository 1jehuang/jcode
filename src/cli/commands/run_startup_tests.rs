use super::*;
use crate::provider::{AccountPin, AccountProviderKind as Kind, CredentialMode, Provider};
use std::collections::BTreeMap;

struct Home {
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    claude_override: Option<String>,
    openai_override: Option<String>,
    _sandbox: crate::auth::test_sandbox::AuthTestSandbox,
}
impl Home {
    fn new() -> Self {
        let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let mut saved = Vec::new();
        for key in [
            "HOME",
            "JCODE_GLOBAL_HOME",
            "CLAUDE_CONFIG_DIR",
            "XDG_CONFIG_HOME",
            "JCODE_ANTHROPIC_API_BASE",
            "JCODE_ANTHROPIC_MODEL",
            "JCODE_OPENAI_MODEL",
            "JCODE_RUN_MCP",
            "JCODE_TEST_SESSION",
            "TMPDIR",
        ] {
            saved.push((key, jcode_env::var_os(key)));
            crate::env::remove_var(key);
        }
        for key in [
            "HOME",
            "JCODE_GLOBAL_HOME",
            "CLAUDE_CONFIG_DIR",
            "XDG_CONFIG_HOME",
        ] {
            crate::env::set_var(key, sandbox.root().join(key));
        }
        crate::env::set_var("JCODE_TEST_SESSION", "1");
        crate::env::set_var("JCODE_RUN_MCP", "0");
        let tmp = sandbox.root().join("tmp");
        std::fs::create_dir(&tmp).unwrap();
        crate::env::set_var("TMPDIR", tmp);
        let claude_override = crate::auth::claude::get_active_account_override();
        let openai_override = crate::auth::codex::get_active_account_override();
        crate::auth::claude::set_active_account_override(None);
        crate::auth::codex::set_active_account_override(None);
        crate::config::Config::invalidate_cache();
        crate::provider::models::reset_model_catalog_services_for_tests();
        Self {
            saved,
            claude_override,
            openai_override,
            _sandbox: sandbox,
        }
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        crate::auth::claude::set_active_account_override(self.claude_override.take());
        crate::auth::codex::set_active_account_override(self.openai_override.take());
        for (key, value) in self.saved.drain(..) {
            match value {
                Some(value) => crate::env::set_var(key, value),
                None => crate::env::remove_var(key),
            }
        }
        crate::config::Config::invalidate_cache();
        crate::provider::models::reset_model_catalog_services_for_tests();
    }
}
fn save(kind: Kind, name: &str) -> String {
    match kind {
        Kind::Claude => {
            crate::auth::claude::upsert_account(crate::auth::claude::AnthropicAccount {
                record_id: None,
                label: name.into(),
                access: format!("{name}-access"),
                refresh: format!("{name}-refresh"),
                expires: i64::MAX,
                email: None,
                subscription_type: Some("max".into()),
                scopes: vec![],
            })
        }
        Kind::OpenAi => crate::auth::codex::upsert_account(crate::auth::codex::OpenAiAccount {
            record_id: None,
            label: name.into(),
            access_token: format!("{name}-access"),
            refresh_token: format!("{name}-refresh"),
            expires_at: Some(i64::MAX),
            account_id: Some(name.into()),
            id_token: None,
            email: None,
        }),
    }
    .unwrap()
}
fn catalog(kind: Kind, label: &str, model: &str) {
    use crate::provider::models::*;
    match kind {
        Kind::Claude => persist_anthropic_model_catalog_for_scope(
            &format!("oauth::{label}"),
            &AnthropicModelCatalog {
                available_models: vec![model.into()],
                context_limits: [(model.into(), 96000)].into(),
            },
        ),
        Kind::OpenAi => persist_openai_model_catalog_for_scope(
            label,
            &OpenAIModelCatalog {
                available_models: vec![model.into()],
                context_limits: [(model.into(), 96000)].into(),
                reasoning_efforts: [(model.into(), vec!["low".into(), "high".into()])].into(),
                service_tiers: [(model.into(), vec!["priority".into()])].into(),
            },
        ),
    }
}
fn pin(kind: Kind, label: &str) -> AccountPin {
    match kind {
        Kind::Claude => crate::auth::account_pins::claude_pin(label),
        Kind::OpenAi => crate::auth::account_pins::openai_pin(label),
    }
    .unwrap()
}

#[test]
fn run_initialization_validates_a_future_model_against_the_selected_native_account() {
    for kind in Kind::ALL {
        for api in [false, true] {
            let _home = Home::new();
            let default = save(kind, "run-default");
            let selected = save(kind, "run-selected");
            match kind {
                Kind::Claude => crate::auth::claude::set_active_account(&default).unwrap(),
                Kind::OpenAi => crate::auth::codex::set_active_account(&default).unwrap(),
            }
            let future = format!("future-run-startup-{}-{api}-v9", kind.key());
            if api {
                let key = "startup-api-fixture-key";
                crate::env::set_var(
                    if kind == Kind::Claude {
                        "ANTHROPIC_API_KEY"
                    } else {
                        "OPENAI_API_KEY"
                    },
                    key,
                );
                use crate::provider::models::*;
                match kind {
                    Kind::Claude => persist_anthropic_model_catalog_for_scope(
                        &anthropic_catalog_scope_for_route(false),
                        &AnthropicModelCatalog {
                            available_models: vec![future.clone()],
                            ..Default::default()
                        },
                    ),
                    Kind::OpenAi => persist_openai_model_catalog_for_scope(
                        &openai_catalog_scope_for_credential(false, key),
                        &OpenAIModelCatalog {
                            available_models: vec![future.clone()],
                            ..Default::default()
                        },
                    ),
                }
            }
            catalog(kind, &default, "default-only-model");
            catalog(
                kind,
                &selected,
                &if api {
                    format!("oauth-{future}")
                } else {
                    future.clone()
                },
            );
            let inactive = if kind == Kind::Claude {
                Kind::OpenAi
            } else {
                Kind::Claude
            };
            let inactive_label = save(inactive, "run-inactive");
            let pins: BTreeMap<_, _> = [
                (kind.key().into(), pin(kind, &selected)),
                (inactive.key().into(), pin(inactive, &inactive_label)),
            ]
            .into();
            match kind {
                Kind::Claude => crate::auth::claude::set_active_account_override(Some(
                    "missing-startup-default".into(),
                )),
                Kind::OpenAi => crate::auth::codex::set_active_account_override(Some(
                    "missing-startup-default".into(),
                )),
            }
            let path = crate::storage::jcode_dir()
                .unwrap()
                .join(if kind == Kind::Claude {
                    "auth.json"
                } else {
                    "openai-auth.json"
                });
            let before = std::fs::read(&path).unwrap();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let _entered = runtime.enter();
            // Native startup is synchronous here; queued prefetches are never polled.
            let provider =
                futures::executor::block_on(crate::cli::provider_init::init_provider_for_run(
                    &match (kind, api) {
                        (Kind::Claude, false) => crate::cli::provider_init::ProviderChoice::Claude,
                        (Kind::OpenAi, false) => crate::cli::provider_init::ProviderChoice::Openai,
                        (Kind::Claude, true) => {
                            crate::cli::provider_init::ProviderChoice::AnthropicApi
                        }
                        (Kind::OpenAi, true) => {
                            crate::cli::provider_init::ProviderChoice::OpenaiApi
                        }
                    },
                    Some(&format!(
                        "{}-{}:{future}",
                        kind.key(),
                        if api { "api" } else { "oauth" }
                    )),
                    false,
                    &pins,
                ))
                .unwrap();
            assert_eq!(provider.model(), future);
            assert_eq!(
                provider.account_pin(kind).unwrap().record_id,
                pins[kind.key()].record_id
            );
            assert_eq!(
                provider.account_pin(inactive).unwrap().record_id,
                pins[inactive.key()].record_id
            );
            assert_eq!(
                provider.credential_mode(),
                if api {
                    CredentialMode::ApiKey
                } else {
                    CredentialMode::OAuth
                }
            );
            assert!(provider.available_models_for_switching().contains(&future));
            if kind == Kind::OpenAi && !api {
                assert_eq!(provider.available_efforts(), ["low", "high", "swarm"]);
                assert_eq!(provider.available_service_tiers(), ["priority", "flex"]);
            }
            if api {
                let rejected =
                    futures::executor::block_on(crate::cli::provider_init::init_provider_for_run(
                        &match kind {
                            Kind::Claude => crate::cli::provider_init::ProviderChoice::Claude,
                            Kind::OpenAi => crate::cli::provider_init::ProviderChoice::Openai,
                        },
                        Some(&format!("{}-oauth:{future}", kind.key())),
                        false,
                        &pins,
                    ));
                assert!(
                    rejected.is_err(),
                    "an API-only catalog must not authorize OAuth"
                );
            }
            assert_eq!(std::fs::read(&path).unwrap(), before);
            match kind {
                Kind::Claude => assert_eq!(
                    crate::auth::claude::get_active_account_override(),
                    Some("missing-startup-default".into())
                ),
                Kind::OpenAi => assert_eq!(
                    crate::auth::codex::get_active_account_override(),
                    Some("missing-startup-default".into())
                ),
            }
        }
    }
}

#[test]
fn run_preparation_refuses_a_removed_captured_record_before_creating_an_agent() {
    let _home = Home::new();
    let label = save(Kind::Claude, "run-removed");
    let pins = [("claude".into(), pin(Kind::Claude, &label))].into();
    crate::auth::claude::remove_account(&label).unwrap();
    let result = futures::executor::block_on(init_run_agent(
        &crate::cli::provider_init::ProviderChoice::Auto,
        None,
        None,
        false,
        &pins,
    ));
    assert!(result.is_err());
    let sessions = crate::storage::jcode_dir().unwrap().join("sessions");
    assert!(!sessions.exists() || std::fs::read_dir(sessions).unwrap().next().is_none());
}

#[test]
fn local_run_accounts_reject_serverless_and_resume_picker_before_auth_reads() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            use clap::Parser;
            for (flags, expected) in [
                (vec!["--serverless"], "cannot be used with --serverless"),
                (
                    vec!["--resume", ""],
                    "requires a concrete --resume session ID",
                ),
            ] {
                let _home = Home::new();
                let mut argv = vec!["jcode"];
                argv.extend(flags);
                argv.extend(["run", "--account", "not-a-local-account", "hello"]);
                let args = crate::cli::args::Args::try_parse_from(argv).unwrap();
                let error =
                    futures::executor::block_on(crate::cli::dispatch::run_main(args)).unwrap_err();
                assert!(error.to_string().contains(expected), "{error:#}");
                let root = crate::storage::jcode_dir().unwrap();
                assert!(!root.join("auth.json").exists());
                assert!(!root.join("openai-auth.json").exists());
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn generic_openai_oauth_route_retains_the_run_pin_and_its_record_identity() {
    let _home = Home::new();
    let default = save(Kind::OpenAi, "route-default");
    let selected = save(Kind::OpenAi, "route-selected");
    crate::auth::codex::set_active_account(&default).unwrap();
    let future = "future-pinned-route-v9";
    catalog(Kind::OpenAi, &default, future);
    catalog(Kind::OpenAi, &selected, future);
    let captured = pin(Kind::OpenAi, &selected);
    let pins = [("openai".into(), captured.clone())].into();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let provider = futures::executor::block_on(crate::cli::provider_init::init_provider_for_run(
        &crate::cli::provider_init::ProviderChoice::Openai,
        Some(&format!("openai-oauth:{future}")),
        false,
        &pins,
    ))
    .unwrap();
    let mut agent = crate::agent::Agent::new(provider.clone(), crate::tool::Registry::empty());
    agent.apply_startup_account_pins(&pins, None).unwrap();
    let route = crate::provider::RouteSelection {
        runtime_key: crate::provider::RuntimeKey::OpenAIOAuth,
        api_method: "openai-oauth".into(),
        model: future.into(),
        provider_label: "OpenAI".into(),
        detail: String::new(),
    };
    agent.set_route_selection(&route).unwrap();
    assert_eq!(provider.oauth_account_pin(), Some(captured.clone()));
    assert_eq!(provider.credential_mode(), CredentialMode::OAuth);
    assert_eq!(provider.model(), future);
    assert_eq!(
        crate::session::Session::load(agent.session_id())
            .unwrap()
            .account_pins["openai"],
        captured
    );
    crate::auth::codex::rename_account(&selected, "route-renamed").unwrap();
    catalog(Kind::OpenAi, "route-renamed", future);
    agent.set_route_selection(&route).unwrap();
    let renamed = pin(Kind::OpenAi, "route-renamed");
    assert_eq!(renamed.record_id, captured.record_id);
    assert_eq!(provider.oauth_account_pin(), Some(renamed.clone()));
    let path = crate::session::session_path(agent.session_id()).unwrap();
    let before = std::fs::read(&path).unwrap();
    let mut replacement = crate::auth::codex::list_accounts()
        .unwrap()
        .into_iter()
        .find(|account| account.label == "route-renamed")
        .unwrap();
    crate::auth::codex::remove_account("route-renamed").unwrap();
    replacement.record_id = None;
    replacement.access_token = "replacement-access".into();
    replacement.refresh_token = "replacement-refresh".into();
    let replacement = crate::auth::codex::upsert_account(replacement).unwrap();
    crate::auth::codex::rename_account(&replacement, "route-renamed").unwrap();
    assert_ne!(
        pin(Kind::OpenAi, "route-renamed").record_id,
        renamed.record_id
    );
    assert!(agent.set_route_selection(&route).is_err());
    assert_eq!(provider.oauth_account_pin(), Some(renamed));
    assert_eq!(provider.model(), future);
    assert_eq!(std::fs::read(path).unwrap(), before);
    assert_eq!(
        crate::auth::codex::default_account_label().unwrap(),
        Some(default)
    );
    agent.mark_closed();
}

#[test]
fn api_only_constructor_and_run_keep_auto_credentials_and_their_future_catalog() {
    let _home = Home::new();
    let key = "api-only-constructor-fixture";
    let future = "future-api-only-run-v9";
    crate::env::set_var("OPENAI_API_KEY", key);
    use crate::provider::models::*;
    persist_openai_model_catalog_for_scope(
        &openai_catalog_scope_for_credential(false, key),
        &OpenAIModelCatalog {
            available_models: vec![future.into()],
            context_limits: [(future.into(), 96000)].into(),
            reasoning_efforts: [(future.into(), vec!["low".into(), "high".into()])].into(),
            service_tiers: [(future.into(), vec!["priority".into()])].into(),
        },
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    crate::cli::startup::register_external_provider_runtimes();
    let provider = crate::provider::MultiProvider::with_preference_fast(true);
    assert_eq!(provider.credential_mode(), CredentialMode::Auto);
    assert!(
        provider
            .available_models_for_switching()
            .contains(&future.into())
    );
    provider.set_model(&format!("openai:{future}")).unwrap();
    assert_eq!(
        provider.active_resolved_credential(),
        Some(jcode_provider_core::ResolvedCredential::ApiKey)
    );
    assert!(provider.oauth_account_pin().is_none());
    for (prefix, mode) in [
        ("openai", CredentialMode::Auto),
        ("openai-api", CredentialMode::ApiKey),
    ] {
        let mut agent = futures::executor::block_on(init_run_agent(
            &crate::cli::provider_init::ProviderChoice::Auto,
            Some(&format!("{prefix}:{future}")),
            None,
            false,
            &BTreeMap::new(),
        ))
        .unwrap();
        let provider = agent.provider_handle();
        assert_eq!(provider.model(), future);
        assert_eq!(provider.credential_mode(), mode);
        assert_eq!(
            provider.active_resolved_credential(),
            Some(jcode_provider_core::ResolvedCredential::ApiKey)
        );
        assert!(
            provider
                .available_models_for_switching()
                .contains(&future.into())
        );
        assert!(
            provider
                .set_model(&format!("openai-oauth:{future}"))
                .is_err()
        );
        assert_eq!(provider.model(), future);
        assert_eq!(provider.credential_mode(), mode);
        agent.mark_closed();
    }
    assert!(crate::auth::codex::list_accounts().unwrap().is_empty());
}

#[test]
fn run_entry_rejects_non_run_command_before_provider_startup() {
    let _home = Home::new();
    let error = futures::executor::block_on(crate::cli::commands::run_single_message_command(
        &crate::cli::provider_init::ProviderChoice::Auto,
        None,
        None,
        &crate::cli::args::Command::Connect,
        &BTreeMap::new(),
    ))
    .unwrap_err();
    assert_eq!(error.to_string(), "Expected a run command");
    assert!(
        !crate::storage::jcode_dir()
            .unwrap()
            .join("auth.json")
            .exists()
    );
}
