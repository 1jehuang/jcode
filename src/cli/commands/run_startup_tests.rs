use super::*;
use crate::provider::{AccountPin, AccountProviderKind as Kind, CredentialMode};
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
            crate::serverless_client::SERVERLESS_RUNTIME_ENV,
            crate::serverless_client::SERVERLESS_GRANT_ENV,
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
fn serverless_repl_requires_gateway_grant_even_with_matching_local_accounts() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            use clap::Parser;
            let _home = Home::new();
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    for local_accounts in [false, true] {
                        if local_accounts {
                            for kind in Kind::ALL {
                                let stored = save(kind, "WORK");
                                crate::auth::account_pins::rename_saved_account(
                                    kind.key(),
                                    &stored,
                                    "WORK",
                                )
                                .unwrap();
                            }
                        }
                        for kind in Kind::ALL {
                            let model = format!("{}-oauth@WORK:future-gateway-model", kind.key());
                            let mut args = crate::cli::args::Args::try_parse_from([
                                "jcode",
                                "--serverless",
                                "--model",
                                &model,
                                "repl",
                            ])
                            .unwrap();
                            // An explicit private socket skips grant exchange and daemon startup.
                            args.socket = Some(format!(
                                "{}/unused.sock",
                                jcode_env::var("JCODE_HOME").unwrap()
                            ));
                            let error = crate::cli::dispatch::run_main(args).await.unwrap_err();
                            assert!(
                                error
                                    .to_string()
                                    .contains("refusing local provider initialization"),
                                "{model}, local_accounts={local_accounts}: {error:#}"
                            );
                        }
                    }
                });
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn serverless_qualified_models_preserve_gateway_labels_without_local_pins() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            use clap::Parser;
            let _home = Home::new();
            for local_accounts in [false, true] {
                if local_accounts {
                    for kind in Kind::ALL {
                        let stored = save(kind, "WORK");
                        crate::auth::account_pins::rename_saved_account(
                            kind.key(),
                            &stored,
                            "WORK",
                        )
                        .unwrap();
                    }
                }
                for kind in Kind::ALL {
                    let model = format!("{}-oauth@WORK:future-gateway-model", kind.key());
                    for command in [vec!["run", "hello"], vec!["repl"]] {
                        let mut argv = vec!["jcode", "--serverless", "--model", &model];
                        argv.extend(command);
                        let mut args = crate::cli::args::Args::try_parse_from(argv).unwrap();
                        let pins = crate::cli::startup_accounts::prepare(&mut args).unwrap();
                        assert!(pins.is_empty());
                        assert_eq!(args.model.as_deref(), Some(model.as_str()));
                    }
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn cli_startup_choices_override_one_family_and_capture_repl_identity_before_waits() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            use clap::Parser;
            let _home = Home::new();
            let claude = save(Kind::Claude, "cli-claude");
            let first = save(Kind::OpenAi, "cli-first");
            let second = save(Kind::OpenAi, "cli-second");
            for (kind, selected, other) in [
                (Kind::OpenAi, &first, &claude),
                (Kind::Claude, &claude, &first),
            ] {
                let mut qualified = crate::cli::args::Args::try_parse_from([
                    "jcode",
                    "--account",
                    other,
                    "--model",
                    &format!(
                        "{}-oauth@{selected}:future-cross-provider-model",
                        kind.key()
                    ),
                    "repl",
                ])
                .unwrap();
                let captured = crate::cli::startup_accounts::prepare(&mut qualified).unwrap();
                assert_eq!(captured.len(), 2);
                assert_eq!(captured[kind.key()], pin(kind, selected));
                assert_eq!(
                    qualified.model,
                    Some(format!("{}-oauth:future-cross-provider-model", kind.key()))
                );
            }
            let mut args = crate::cli::args::Args::try_parse_from([
                "jcode",
                "--account",
                &claude,
                "--account",
                &first,
                "--model",
                &format!("openai-oauth@{second}:future-cli-model"),
                "run",
                "--account",
                &second,
                "hello",
            ])
            .unwrap();
            let pins = crate::cli::startup_accounts::prepare(&mut args).unwrap();
            assert_eq!(pins["claude"], pin(Kind::Claude, &claude));
            assert_eq!(pins["openai"], pin(Kind::OpenAi, &second));
            assert_eq!(args.model.as_deref(), Some("openai-oauth:future-cli-model"));
            let mut repl =
                crate::cli::args::Args::try_parse_from(["jcode", "--account", &second, "repl"])
                    .unwrap();
            let captured = crate::cli::startup_accounts::prepare(&mut repl).unwrap();
            crate::auth::account_pins::rename_saved_account("openai", &second, "cli-renamed")
                .unwrap();
            save(Kind::OpenAi, &second);
            assert_eq!(
                crate::auth::account_selectors::normalize(&captured).unwrap()["openai"].label,
                "cli-renamed"
            );
            for argv in [
                vec![
                    "jcode",
                    "--account",
                    &first,
                    "--account",
                    &second,
                    "run",
                    "hello",
                ],
                vec![
                    "jcode",
                    "run",
                    "--account",
                    &first,
                    "--account",
                    &second,
                    "hello",
                ],
            ] {
                let mut args = crate::cli::args::Args::try_parse_from(argv).unwrap();
                assert!(crate::cli::startup_accounts::prepare(&mut args).is_err());
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn daemon_startup_selectors_never_read_local_auth_and_unsupported_commands_reject_first() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            use clap::Parser;
            let _home = Home::new();
            let path = crate::storage::jcode_dir().unwrap().join("auth.json");
            std::fs::write(&path, "malformed-laptop-auth").unwrap();
            for suffix in [
                vec![],
                vec!["self-dev"],
                vec!["connect"],
                vec!["--ssh", "private-host"],
            ] {
                let mut argv = vec!["jcode", "--account", "host-only-account"];
                argv.extend(suffix);
                let mut args = crate::cli::args::Args::try_parse_from(argv).unwrap();
                assert!(
                    crate::cli::startup_accounts::prepare(&mut args)
                        .unwrap()
                        .is_empty()
                );
                assert_eq!(args.startup_accounts, ["host-only-account"]);
            }
            for suffix in [vec!["serve"], vec!["--serverless"], vec!["--resume", ""]] {
                let mut argv = vec!["jcode", "--account", "host-only-account"];
                argv.extend(suffix);
                let mut args = crate::cli::args::Args::try_parse_from(argv).unwrap();
                let error = crate::cli::startup_accounts::prepare(&mut args).unwrap_err();
                assert!(!format!("{error:#}").contains("malformed-laptop-auth"));
            }
            assert_eq!(
                std::fs::read_to_string(path).unwrap(),
                "malformed-laptop-auth"
            );
        })
        .unwrap()
        .join()
        .unwrap();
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
