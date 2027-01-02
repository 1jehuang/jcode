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
