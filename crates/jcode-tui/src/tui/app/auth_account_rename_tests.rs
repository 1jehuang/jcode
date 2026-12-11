use super::*;
use crate::tui::app::auth::claude_login::tests::TestHome;

#[test]
fn rename_command_preserves_spaces_and_supports_literal_delimiters() {
    let _home = TestHome::new();
    for (input, old, new) in [
        (
            "/account claude rename old => New  Account",
            "old",
            "New  Account",
        ),
        (
            "/accounts openai rename Old  Account => New Account",
            "Old  Account",
            "New Account",
        ),
        (
            r#"/account openai rename ["Old => Name", "New => Name"]"#,
            "Old => Name",
            "New => Name",
        ),
    ] {
        let command = super::super::parse_account_command(input).unwrap().unwrap();
        assert!(
            matches!(command, AccountCommand::Rename { label, new_label, .. } if label == old && new_label == new)
        );
    }
    for input in ["old", " => new", "old => ", "[\"old\"]", "[\"old\",42]"] {
        assert!(parse_rename_names(input).is_err());
    }
}

fn renamed() -> jcode_provider_core::AccountPin {
    jcode_provider_core::AccountPin {
        label: "new-name".into(),
        identity: Some("id:workspace".into()),
        record_id: Some("same-row".into()),
    }
}

#[test]
fn rename_acknowledgement_updates_only_the_same_identity_and_keeps_later_account_choices() {
    let _home = TestHome::new();
    let mut app = crate::tui::app::tests::create_test_app();
    let expected = renamed();
    let mut old = expected.clone();
    old.label = "old-name".into();
    app.session
        .account_pins
        .insert("openai".into(), old.clone());
    app.session.route_api_method = Some("openai-oauth@old-name".into());
    app.session.provider_key = app.session.route_api_method.clone();
    app.session.model = Some("openai-oauth@old-name:gpt-future".into());
    app.remote_provider_name = Some("OpenAI".into());
    app.remote_provider_oauth_account_label = Some("old-name".into());
    let data = serde_json::json!({"account_renamed":{"provider":"openai","old_label":"old-name","pin":expected,"active_route_renamed":true}});
    app.apply_account_rename_result(&data);
    assert_eq!(
        app.session.route_api_method.as_deref(),
        Some("openai-oauth@new-name")
    );
    assert_eq!(
        app.session.model.as_deref(),
        Some("openai-oauth@new-name:gpt-future")
    );
    assert_eq!(
        app.remote_provider_oauth_account_label.as_deref(),
        Some("new-name")
    );
    old.record_id = Some("later-row".into());
    app.session
        .account_pins
        .insert("openai".into(), old.clone());
    app.session.route_api_method = Some("openai-oauth@old-name".into());
    app.remote_provider_oauth_account_label = Some("old-name".into());
    app.apply_account_rename_result(&data);
    assert_eq!(app.session.account_pins["openai"], old);
    assert_eq!(
        app.remote_provider_oauth_account_label.as_deref(),
        Some("old-name")
    );
}

#[test]
fn runtime_rename_uses_wire_acknowledgement_without_reading_or_writing_laptop_credentials() {
    use crate::protocol::{Request, ServerEvent};
    use tokio::io::{AsyncBufReadExt, BufReader};
    let _home = TestHome::new();
    for ssh in ["", "private-test-host"] {
        crate::env::set_var("JCODE_SSH_REMOTE", ssh);
        let mut app = crate::tui::app::tests::create_test_app();
        app.is_remote = true;
        app.is_processing = true;
        app.current_message_id = Some(987);
        app.input = "keep my draft".into();
        app.remote_provider_name = Some("OpenAI".into());
        app.remote_provider_oauth_account_label = Some("old-name".into());
        let expected = renamed();
        let mut old = expected.clone();
        old.label = "old-name".into();
        app.session
            .account_pins
            .insert("openai".into(), old.clone());
        app.session.route_api_method = Some("openai-oauth@old-name".into());
        let path = crate::storage::jcode_dir()
            .unwrap()
            .join("openai-auth.json");
        std::fs::write(&path, "invalid laptop credentials must stay unread").unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let peer = remote.take_dummy_peer().unwrap();
        let (reader, _writer) = peer.into_split();
        let mut reader = BufReader::new(reader);
        let command = || AccountCommand::Rename {
            provider_id: "openai".into(),
            label: "old-name".into(),
            new_label: expected.label.clone(),
        };
        rt.block_on(super::super::execute_account_command_remote(
            &mut app,
            command(),
            &mut remote,
        ))
        .unwrap();
        let mut line = String::new();
        rt.block_on(tokio::time::timeout(
            std::time::Duration::from_secs(1),
            reader.read_line(&mut line),
        ))
        .unwrap()
        .unwrap();
        let Request::RuntimeCommand {
            id,
            command: wire_command,
            args,
        } = serde_json::from_str(&line).unwrap()
        else {
            panic!("rename must be a control request")
        };
        assert_eq!(wire_command, "ssh_account");
        assert_eq!(args, ["rename", "openai", "old-name", "new-name"]);
        assert_eq!(app.session.account_pins["openai"], old);
        let event = |id| ServerEvent::RuntimeCommandResult {
            id,
            command: "ssh_account".into(),
            data: serde_json::json!({"operation":"rename","account_renamed":{"provider":"openai","old_label":"old-name","pin":expected,"active_route_renamed":true}}),
            message: "Renamed on runtime host".into(),
        };
        app.handle_server_event(event(id + 100), &mut remote);
        assert_eq!(
            app.session.account_pins["openai"], old,
            "unowned reply cannot apply a rename"
        );
        app.handle_server_event(
            ServerEvent::Error {
                id,
                message: "fixture rename rejected".into(),
                retry_after_secs: None,
            },
            &mut remote,
        );
        app.handle_server_event(event(id), &mut remote);
        assert_eq!(
            app.session.account_pins["openai"], old,
            "failed/completed requests cannot apply late success"
        );
        rt.block_on(super::super::execute_account_command_remote(
            &mut app,
            command(),
            &mut remote,
        ))
        .unwrap();
        line.clear();
        rt.block_on(tokio::time::timeout(
            std::time::Duration::from_secs(1),
            reader.read_line(&mut line),
        ))
        .unwrap()
        .unwrap();
        let Request::RuntimeCommand { id, .. } = serde_json::from_str(&line).unwrap() else {
            unreachable!()
        };
        app.handle_server_event(event(id), &mut remote);
        assert_eq!(app.session.account_pins["openai"], expected);
        assert_eq!(
            app.session.route_api_method.as_deref(),
            Some("openai-oauth@new-name")
        );
        assert_eq!(
            app.remote_provider_oauth_account_label.as_deref(),
            Some("new-name")
        );
        assert!(app.is_processing);
        assert_eq!(app.current_message_id, Some(987));
        assert_eq!(app.input(), "keep my draft");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "invalid laptop credentials must stay unread"
        );
    }
}

#[test]
fn rename_acknowledgement_preserves_api_later_selection_and_requires_identity_evidence() {
    let _home = TestHome::new();
    let mut app = crate::tui::app::tests::create_test_app();
    let expected = renamed();
    app.remote_provider_name = Some("OpenAI".into());
    app.remote_provider_oauth_account_label = Some("old-name".into());
    let data = |pin: &jcode_provider_core::AccountPin| serde_json::json!({"account_renamed":{"provider":"openai","old_label":"old-name","pin":pin,"active_route_renamed":true}});
    let mut weak = expected.clone();
    weak.record_id = None;
    app.apply_account_rename_result(&data(&weak));
    assert!(app.session.account_pins.is_empty());
    app.pending_account_switch_target = Some(crate::tui::AccountPickerAction::Switch {
        provider_id: "openai".into(),
        label: "later-choice".into(),
    });
    app.apply_account_rename_result(&data(&expected));
    assert!(app.session.account_pins.is_empty());
    assert_eq!(
        app.remote_provider_oauth_account_label.as_deref(),
        Some("old-name")
    );
    app.pending_account_switch_target = None;
    app.apply_account_rename_result(&data(&expected));
    assert_eq!(app.session.account_pins["openai"], expected);
    assert_eq!(
        app.session.route_api_method.as_deref(),
        Some("openai-oauth@new-name")
    );
    let mut old = expected.clone();
    old.label = "old-name".into();
    app.session.account_pins.insert("openai".into(), old);
    app.session.route_api_method = Some("openai-api-key".into());
    app.remote_provider_oauth_account_label = Some("old-name".into());
    app.apply_account_rename_result(&data(&expected));
    assert_eq!(app.session.account_pins["openai"], expected);
    assert_eq!(
        app.session.route_api_method.as_deref(),
        Some("openai-api-key")
    );
    assert_eq!(
        app.remote_provider_oauth_account_label.as_deref(),
        Some("old-name")
    );
}

#[test]
fn local_rename_persists_inactive_pin_without_changing_api_route_or_login() {
    let _home = TestHome::new();
    let label = crate::auth::codex::upsert_account(crate::auth::codex::OpenAiAccount {
        record_id: None,
        label: "original".into(),
        access_token: "offline-local-access".into(),
        refresh_token: "offline-local-refresh".into(),
        id_token: None,
        account_id: Some("local-workspace".into()),
        expires_at: Some(i64::MAX),
        email: None,
    })
    .unwrap();
    let original = crate::auth::account_pins::openai_pin(&label).unwrap();
    let mut app = crate::tui::app::tests::create_test_app();
    app.session
        .account_pins
        .insert("openai".into(), original.clone());
    app.session.route_api_method = Some("openai-api-key".into());
    app.session.model = Some("openai-api:gpt-offline".into());
    let before_mode = app.provider.credential_mode();
    super::super::execute_account_command_local(
        &mut app,
        AccountCommand::Rename {
            provider_id: "openai".into(),
            label,
            new_label: "Local Account".into(),
        },
    );
    assert_eq!(app.provider.credential_mode(), before_mode);
    assert_eq!(
        app.session.route_api_method.as_deref(),
        Some("openai-api-key")
    );
    assert_eq!(app.session.model.as_deref(), Some("openai-api:gpt-offline"));
    assert_eq!(
        app.session.account_pins["openai"].record_id,
        original.record_id
    );
    assert_eq!(app.session.account_pins["openai"].label, "Local Account");
    let saved = crate::session::Session::load(&app.session.id).unwrap();
    assert_eq!(saved.account_pins, app.session.account_pins);
    let (credentials, resolved) = crate::auth::account_pins::load_openai(&original).unwrap();
    assert_eq!(resolved, "Local Account");
    assert_eq!(credentials.access_token, "offline-local-access");
    assert_eq!(credentials.refresh_token, "offline-local-refresh");
    assert!(
        app.display_messages()
            .last()
            .unwrap()
            .content
            .contains("Renamed openai account")
    );
}

struct AccountRouteTestProvider {
    name: &'static str,
    route: std::sync::RwLock<crate::provider::RouteSelection>,
    pins: std::collections::BTreeMap<String, jcode_provider_core::AccountPin>,
}

#[async_trait::async_trait]
impl Provider for AccountRouteTestProvider {
    async fn complete(
        &self,
        _: &[crate::message::Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<jcode_provider_core::EventStream> {
        anyhow::bail!("account route tests never send provider requests")
    }
    fn name(&self) -> &str {
        self.name
    }
    fn model(&self) -> String {
        self.route.read().unwrap().model.clone()
    }
    fn set_route_selection(&self, route: &crate::provider::RouteSelection) -> anyhow::Result<()> {
        anyhow::ensure!(route.api_method != "rejected", "fixture route rejected");
        *self.route.write().unwrap() = route.clone();
        Ok(())
    }
    fn oauth_account_pin(&self) -> Option<jcode_provider_core::AccountPin> {
        self.pins
            .get(&self.route.read().unwrap().api_method)
            .cloned()
    }
    fn oauth_account_label(&self) -> Option<String> {
        self.oauth_account_pin().map(|pin| pin.label)
    }
    fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        Some(if self.oauth_account_pin().is_some() {
            jcode_provider_core::ResolvedCredential::Oauth
        } else {
            jcode_provider_core::ResolvedCredential::ApiKey
        })
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            name: self.name,
            route: std::sync::RwLock::new(self.route.read().unwrap().clone()),
            pins: self.pins.clone(),
        })
    }
}

fn assert_local_account_route_pins(picker: bool) {
    let _home = TestHome::new();
    for (key, name, method) in [
        ("openai", "OpenAI", "openai-oauth"),
        ("claude", "Claude", "claude-oauth"),
    ] {
        let pins = ["first", "second"].map(|suffix| {
            let label = if key == "openai" {
                crate::auth::codex::upsert_account(crate::auth::codex::OpenAiAccount {
                    record_id: None,
                    label: suffix.into(),
                    access_token: format!("fixture-{suffix}-access"),
                    refresh_token: format!("fixture-{suffix}-refresh"),
                    id_token: None,
                    account_id: Some(format!("fixture-{suffix}-workspace")),
                    expires_at: Some(i64::MAX),
                    email: None,
                })
                .unwrap()
            } else {
                crate::auth::claude::upsert_account(crate::auth::claude::AnthropicAccount {
                    record_id: None,
                    label: suffix.into(),
                    access: format!("fixture-{suffix}-access"),
                    refresh: format!("fixture-{suffix}-refresh"),
                    expires: i64::MAX,
                    email: None,
                    subscription_type: None,
                    scopes: vec![],
                })
                .unwrap()
            };
            if key == "openai" {
                crate::auth::account_pins::openai_pin(&label).unwrap()
            } else {
                crate::auth::account_pins::claude_pin(&label).unwrap()
            }
        });
        let route = |api_method: String| crate::provider::RouteSelection {
            provider_label: name.into(),
            model: "fixture-model".into(),
            runtime_key: jcode_provider_core::RuntimeKey::from_api_method(
                &crate::provider::ModelRouteApiMethod::parse(&api_method),
                name,
            ),
            api_method,
            detail: String::new(),
        };
        for case in ["rejected", "api", "remote", "selected"] {
            let initial = route(format!("{method}@{}", pins[0].label));
            let selected = route(match case {
                "rejected" => "rejected".into(),
                "api" => format!("{key}-api"),
                _ => format!("{method}@{}", pins[1].label),
            });
            let mut app = crate::tui::app::tests::create_test_app();
            app.provider = Arc::new(AccountRouteTestProvider {
                name,
                route: std::sync::RwLock::new(initial.clone()),
                pins: pins
                    .iter()
                    .map(|pin| (format!("{method}@{}", pin.label), pin.clone()))
                    .collect(),
            });
            app.session.route_api_method = Some(initial.api_method.clone());
            app.finalize_model_switch(&initial.routed_model_spec());
            assert_eq!(app.session.account_pins[key], pins[0]);
            let other = if key == "openai" { "claude" } else { "openai" };
            let inactive = renamed();
            app.session
                .account_pins
                .insert(other.into(), inactive.clone());
            app.session.save().unwrap();
            app.is_remote = case == "remote";
            if picker {
                app.inline_interactive_state = Some(crate::tui::InlineInteractiveState {
                    kind: crate::tui::PickerKind::Model,
                    entries: vec![crate::tui::PickerEntry {
                        name: selected.model.clone(),
                        options: vec![crate::tui::PickerOption {
                            provider: selected.provider_label.clone(),
                            api_method: selected.api_method.clone(),
                            available: true,
                            detail: String::new(),
                            estimated_reference_cost_micros: None,
                        }],
                        action: crate::tui::PickerAction::Model,
                        selected_option: 0,
                        is_current: false,
                        is_default: false,
                        is_favorite: false,
                        recommended: false,
                        recommendation_rank: usize::MAX,
                        usage_score: 0,
                        old: false,
                        created_date: None,
                        effort: None,
                    }],
                    filtered: vec![0],
                    selected: 0,
                    column: 0,
                    filter: String::new(),
                    preview: true,
                });
                app.handle_inline_interactive_key(
                    crossterm::event::KeyCode::Enter,
                    crossterm::event::KeyModifiers::NONE,
                )
                .unwrap();
            } else {
                app.pending_fallback_offer = Some(PendingFallbackOffer {
                    selection: selected.clone(),
                    target_label: "selected route".into(),
                    from_label: "initial route".into(),
                    remote_resend: None,
                });
                assert!(app.apply_pending_fallback_offer());
            }
            let expected = if case == "selected" {
                &pins[1]
            } else {
                &pins[0]
            };
            assert_eq!(app.session.account_pins[key], *expected, "{key}/{case}");
            assert_eq!(app.session.account_pins[other], inactive);
            let saved = crate::session::Session::load(&app.session.id).unwrap();
            assert_eq!(saved.account_pins, app.session.account_pins);
            if case == "remote" {
                assert_eq!(app.pending_route_selection, Some(selected));
                assert_eq!(app.provider.oauth_account_pin(), Some(pins[0].clone()));
            } else {
                assert_eq!(
                    crate::provider::account_routes::ensure_account_identity(
                        app.provider.as_ref(),
                        &app.session,
                    )
                    .unwrap(),
                    case != "api"
                );
                if case == "selected" {
                    app.session.account_pins.insert(key.into(), pins[0].clone());
                    assert!(
                        crate::provider::account_routes::ensure_account_identity(
                            app.provider.as_ref(),
                            &app.session,
                        )
                        .is_err(),
                        "a genuinely stale pin must still fail closed"
                    );
                }
            }
        }
    }
}

#[test]
fn local_model_picker_records_selected_account_pin() {
    assert_local_account_route_pins(true);
}

#[test]
fn local_fallback_offer_records_selected_account_pin() {
    assert_local_account_route_pins(false);
}
