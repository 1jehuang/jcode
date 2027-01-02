use super::*;
use crate::protocol::ServerEvent;
use jcode_provider_core::{AccountPin, ResolvedCredential};

#[test]
fn remote_unpin_uses_host_and_rejects_stale_unowned_or_failed_acknowledgements() {
    let _home = TestHome::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for control in [
        "valid",
        "unowned",
        "failed",
        "new-choice",
        "failed-choice",
        "other-session",
        "new-model",
    ] {
        let mut app = crate::tui::app::tests::create_test_app();
        runtime.block_on(async {
            app.is_remote = true;
            app.remote_session_id = Some("host-session".into());
            app.remote_provider_model = Some("arbitrary-future-model".into());
            app.remote_provider_name = Some("OpenAI".into());
            app.remote_provider_oauth_account_label = Some("old".into());
            app.remote_resolved_credential = Some(ResolvedCredential::Oauth);
            app.session.route_api_method = Some("openai-oauth@old".into());
            let pin = AccountPin { label: "old".into(), identity: Some("id:host-workspace".into()), record_id: Some("host-record".into()) };
            app.session.account_pins.insert("openai".into(), pin.clone());
            app.session.account_pins.insert("claude".into(), AccountPin::new("keep-other-family", None));
            app.current_message_id = Some(99);
            app.is_processing = true;
            app.provider_session_id = Some("host-upstream-conversation".into());
            app.input = "keep draft".into();
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            let id = remote.runtime_command("ssh_account", vec!["unpin".into(), "openai".into()]).await.unwrap();
            app.remember_account_unpin(id, "openai");
            let reply = |id| ServerEvent::RuntimeCommandResult {
                id, command: "ssh_account".into(), message: "Unpinned on host".into(),
                data: serde_json::json!({"operation":"unpin", "account_unpinned": {
                    "provider":"openai", "session_id":"host-session", "active_changed":true, "persisted":true,
                    "before":{"pin":pin,"route_api_method":"openai-oauth@old", "model":"arbitrary-future-model", "provider":"OpenAI", "account_label":"old", "resolved_credential":"oauth"},
                    "after":{"pin":null,"route_api_method":"openai-oauth","provider_key":"openai-oauth", "model":"arbitrary-future-model", "account_label":"new-default"}
                }}),
            };
            match control {
                "unowned" => { app.handle_server_event(reply(id + 100), &mut remote); assert!(app.session.account_pins.contains_key("openai")); }
                "failed" => { app.handle_server_event(ServerEvent::Error { id, message:"busy".into(), retry_after_secs:None }, &mut remote); }
                "new-choice" => app.account_selection_changed(),
                "failed-choice" => { assert!(app.apply_window_account_selection("invalid", |_| anyhow::bail!("invalid choice")).is_err()); }
                "other-session" => app.remote_session_id = Some("new-host-session".into()),
                "new-model" => app.remote_provider_model = Some("newer-model".into()),
                _ => {}
            }
            app.handle_server_event(reply(id), &mut remote);
            let applied = matches!(control, "valid" | "unowned" | "failed-choice");
            assert_eq!(!app.session.account_pins.contains_key("openai"), applied, "{control}");
            assert!(app.session.account_pins.contains_key("claude"));
            assert_eq!(app.provider_session_id.is_none(), applied, "{control}");
            assert_eq!(app.remote_provider_oauth_account_label.as_deref(), Some(if applied { "new-default" } else { "old" }));
            assert!(app.is_processing);
            assert_eq!(app.current_message_id, Some(99));
            assert_eq!(app.input, "keep draft");
        });
    }
    // Both normal shared-daemon and SSH clients use host commands; no local auth lookup.
    let mut app = crate::tui::app::tests::create_test_app();
    runtime.block_on(async {
        app.is_remote = true;
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        crate::tui::app::auth::auth_account_commands::execute_account_command_remote(
            &mut app,
            AccountCommand::SetDefaultAccount {
                provider_id: "openai".into(),
                label: "only-on-host".into(),
            },
            &mut remote,
        )
        .await
        .unwrap();
        crate::tui::app::auth::auth_account_commands::execute_account_command_remote(
            &mut app,
            AccountCommand::Unpin {
                provider_id: "openai".into(),
            },
            &mut remote,
        )
        .await
        .unwrap();
        assert!(app.session.account_pins.is_empty());
    });
}
