use super::*;
use crate::protocol::{Request, ServerEvent};
use crate::provider::account_routes::{AccountWindowSnapshot, AccountWindowState};
use jcode_provider_core::{AccountPin, AccountProviderKind as Kind, ResolvedCredential};
use tokio::io::AsyncBufReadExt;

fn snapshot() -> AccountWindowSnapshot {
    AccountWindowSnapshot {
        session_id: "host-window".into(),
        model: "host-model".into(),
        provider: "OpenAI".into(),
        credential: Some(ResolvedCredential::Oauth),
        active_label: Some("host-current".into()),
        route_api_method: Some("openai-oauth".into()),
        provider_key: Some("openai-oauth".into()),
        accounts: std::collections::BTreeMap::from([
            (
                "openai".into(),
                AccountWindowState {
                    pin: None,
                    label: Some("host-current".into()),
                    default_label: Some("host-default".into()),
                },
            ),
            (
                "claude".into(),
                AccountWindowState {
                    pin: Some(AccountPin::new("inactive-host", Some("id:host".into()))),
                    label: Some("inactive-host".into()),
                    default_label: Some("claude-default".into()),
                },
            ),
        ]),
    }
}

#[test]
fn remote_account_metadata_refreshes_on_existing_usage_and_idle_events() {
    let _home = TestHome::new();
    let mut app = crate::tui::app::tests::create_test_app();
    app.is_remote = true;
    app.remote_session_id = Some("host-window".into());
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let peer = remote.take_dummy_peer().unwrap();
        let (reader, _writer) = peer.into_split();
        let mut reader = tokio::io::BufReader::new(reader);
        for event in [ServerEvent::AccountUsage { id: 1, anthropic: vec![], openai: vec![] }, ServerEvent::Done { id: 2 }] {
            app.handle_server_event(event, &mut remote);
            let mut line = String::new();
            tokio::time::timeout(std::time::Duration::from_secs(1), reader.read_line(&mut line)).await.unwrap().unwrap();
            assert!(matches!(serde_json::from_str::<Request>(&line).unwrap(), Request::RuntimeCommand { command, args, .. } if command=="ssh_account" && args==["window"]));
        }
    });
}
#[test]
fn remote_window_metadata_is_host_only_guarded_and_never_a_turn_terminal() {
    let _home = TestHome::new();
    for control in [
        "valid",
        "superseded",
        "generation",
        "session",
        "model",
        "provider",
        "billing",
        "pending-choice",
        "malformed",
        "unsupported",
    ] {
        let mut app = crate::tui::app::tests::create_test_app();
        app.is_remote = true;
        app.remote_session_id = Some("host-window".into());
        app.remote_provider_name = Some("OpenAI".into());
        app.remote_provider_model = Some("host-model".into());
        app.remote_resolved_credential = Some(ResolvedCredential::Oauth);
        app.remote_provider_oauth_account_label = Some("host-current".into());
        app.session.route_api_method = Some("openai-oauth@host-current".into());
        app.session
            .account_pins
            .insert("openai".into(), AccountPin::new("old-pin", None));
        app.is_processing = true;
        app.current_message_id = Some(777);
        app.input = "keep draft".into();
        app.idle_hibernation.frame = Some(ratatui::buffer::Buffer::empty(
            ratatui::layout::Rect::new(0, 0, 40, 4),
        ));
        app.inline_interactive_state = Some(crate::tui::InlineInteractiveState {
            kind: crate::tui::PickerKind::Account,
            entries: ["host-current", "host-default"]
                .map(|label| {
                    App::account_credential_entry(
                        label.into(),
                        "OpenAI".into(),
                        "remote OAuth".into(),
                        String::new(),
                        crate::tui::PickerAction::Account(
                            crate::tui::AccountPickerAction::Switch {
                                provider_id: "openai".into(),
                                label: label.into(),
                            },
                        ),
                    )
                })
                .into(),
            filtered: vec![1],
            selected: 0,
            column: 0,
            filter: "keep filter".into(),
            preview: false,
        });
        let path = crate::storage::jcode_dir()
            .unwrap()
            .join("openai-auth.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "invalid laptop store must remain unread").unwrap();
        assert!(app.window_account_state(Kind::OpenAi).is_none());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            let peer = remote.take_dummy_peer().unwrap();
            let (reader, _writer) = peer.into_split();
            let mut reader = tokio::io::BufReader::new(reader);
            app.request_window_accounts(&mut remote);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let Request::RuntimeCommand {
                mut id,
                command,
                args,
            } = serde_json::from_str(&line).unwrap()
            else {
                panic!("expected a host metadata control")
            };
            assert_eq!(command, "ssh_account");
            assert_eq!(args, ["window"]);
            let count = app.display_messages.len();
            let response = |id, data: AccountWindowSnapshot| ServerEvent::RuntimeCommandResult {
                id,
                command: "ssh_account".into(),
                data: serde_json::json!({"operation":"window","account_window":data}),
                message: String::new(),
            };
            app.handle_server_event(response(id + 100, snapshot()), &mut remote);
            assert_eq!(
                app.display_messages.len(),
                count,
                "unowned metadata must not become chat"
            );
            if control == "superseded" {
                app.request_window_accounts(&mut remote);
                line.clear();
                reader.read_line(&mut line).await.unwrap();
                let Request::RuntimeCommand { id: newer, .. } =
                    serde_json::from_str(&line).unwrap()
                else {
                    unreachable!()
                };
                app.handle_server_event(response(id, snapshot()), &mut remote);
                assert_eq!(app.session.account_pins["openai"].label, "old-pin");
                id = newer;
            }
            let mut data = snapshot();
            match control {
                "generation" => app.account_selection_changed(),
                "session" => data.session_id = "another-window".into(),
                "model" => data.model = "another-model".into(),
                "provider" => data.provider = "Claude".into(),
                "billing" => data.credential = Some(ResolvedCredential::ApiKey),
                "pending-choice" => app.account_controls.pending_switch = Some(900),
                _ => {}
            }
            let event = if control == "unsupported" {
                ServerEvent::Error {
                    id,
                    message: "Unsupported account operation".into(),
                    retry_after_secs: None,
                }
            } else {
                ServerEvent::RuntimeCommandResult {
                    id,
                    command: "ssh_account".into(),
                    data: if control == "malformed" {
                        serde_json::json!({"account_window":"bad"})
                    } else {
                        serde_json::json!({"operation":"window","account_window":data})
                    },
                    message: String::new(),
                }
            };
            app.handle_server_event(event, &mut remote);
            assert_eq!(app.display_messages.len(), count, "{control}");
            assert!(app.is_processing);
            assert_eq!(app.current_message_id, Some(777));
            assert_eq!(app.input, "keep draft");
            assert!(
                app.idle_hibernation.frame.is_some(),
                "account metadata must not wake idle UI"
            );
            if matches!(control, "valid" | "superseded") {
                let state = app.window_account_state(Kind::OpenAi).unwrap();
                assert_eq!(state.default_label.as_deref(), Some("host-default"));
                assert!(state.pin.is_none());
                assert!(!app.session.account_pins.contains_key("openai"));
                assert_eq!(app.session.account_pins["claude"].label, "inactive-host");
                assert_eq!(
                    app.session.route_api_method.as_deref(),
                    Some("openai-oauth"),
                    "serving an account must not turn a default follower into an explicit pin"
                );
                let picker = app.inline_interactive_state.as_ref().unwrap();
                assert!(picker.entries[0].is_current);
                assert!(!picker.entries[0].is_default);
                assert!(picker.entries[1].is_default);
                assert!(!picker.entries[1].is_current);
                assert_eq!(picker.selected, 0);
                assert_eq!(picker.filtered, [1]);
                assert_eq!(picker.filter, "keep filter");
            } else {
                assert_eq!(
                    app.session
                        .account_pins
                        .get("openai")
                        .map(|pin| pin.label.as_str()),
                    Some("old-pin"),
                    "{control}"
                );
            }
            app.handle_server_event(response(id, snapshot()), &mut remote);
            assert_eq!(
                app.display_messages.len(),
                count,
                "duplicate metadata must not become chat"
            );
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                "invalid laptop store must remain unread"
            );
        });
    }
}

#[test]
fn local_account_rows_separate_window_pin_default_and_api_billing() {
    let _home = TestHome::new();
    let a = crate::auth::codex::upsert_account_from_tokens(
        "a",
        "view-a",
        "view-a-refresh",
        None,
        Some(i64::MAX),
    )
    .unwrap();
    let b = crate::auth::codex::upsert_account_from_tokens(
        "b",
        "view-b",
        "view-b-refresh",
        None,
        Some(i64::MAX),
    )
    .unwrap();
    crate::auth::codex::set_default_account(&a).unwrap();
    let provider = Arc::new(WindowAccount::default());
    provider
        .set_account_pin(
            Kind::OpenAi,
            Some(crate::auth::account_pins::openai_pin(&b).unwrap()),
        )
        .unwrap();
    let mut app = crate::tui::app::tests::create_test_app();
    app.provider = provider.clone();
    app.session
        .account_pins
        .insert("openai".into(), provider.oauth_account_pin().unwrap());
    for api in [false, true] {
        provider.1.store(api, std::sync::atomic::Ordering::Release);
        let (entries, _) = app.build_openai_inline_account_picker();
        for (label, current, default) in [(&a, false, true), (&b, !api, false)] {
            let entry=entries.iter().find(|entry|matches!(&entry.action,crate::tui::PickerAction::Account(crate::tui::AccountPickerAction::Switch { label:selected,.. }) if selected==label)).unwrap();
            assert_eq!(entry.is_current, current);
            assert_eq!(entry.is_default, default);
            if label == &b {
                assert!(entry.options[0].api_method.contains("pinned"));
                assert_eq!(entry.options[0].api_method.contains("current"), !api);
            }
        }
        assert_eq!(
            crate::auth::codex::default_account_label().unwrap(),
            Some(a.clone())
        );
    }
}
