//! Socket-level tests. A notice is never a History payload, a user submission
//! or proof that a tool succeeded.
use super::*;
use crate::protocol::{NotificationType, Request};
use crate::tui::app::tests::create_test_app;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, BufReader};

#[path = "hosted_input_tests.rs"]
mod input_guard;

const SID: &str = "session_reconnect_test";
const OTHER: &str = "session_other";
const WITNESS: &str = "aaaa0000-1111-4222-8333-bbbbbbbbbbbb";
const TURN: &str = "eeee0000-1111-4222-8333-fffffffffffe";
const CODE: &str = "feedbeef1234";

fn fixture() -> App {
    let mut app = create_test_app();
    app.is_remote = true;
    app.is_replay = false;
    app.remote_session_id = Some(SID.into());
    app.remote_provider_name = Some("serverless".into());
    app.input = "unsubmitted draft".into();
    app.cursor_pos = 3;
    app
}

fn write_witness(refresh: Option<&str>, unknown: bool) {
    let path = crate::storage::jcode_dir()
        .unwrap()
        .join("cloud/native-turns")
        .join(format!("{:x}.json", Sha256::digest(SID.as_bytes())));
    let fence = unknown.then(|| json!({"unknown": {"turn_id": TURN, "code": CODE}}));
    let cursor = json!({
        "scope": vec![0_u8; 32], "head": null,
        "pending": unknown.then(|| json!({"turn_id": TURN, "message_id": "local"})),
        "refresh": refresh, "fence": fence
    });
    crate::storage::write_json_secret(&path, &cursor).unwrap();
}

fn notice(channel: String) -> ServerEvent {
    ServerEvent::Notification {
        from_session: "jcode".into(),
        from_name: Some("Serverless".into()),
        notification_type: NotificationType::Message {
            scope: Some("background_activity".into()),
            channel: Some(channel),
            tldr: None,
        },
        message: "unauthenticated chat text".into(),
    }
}

fn refresh() -> ServerEvent {
    notice(format!("hosted-history/{SID}/{WITNESS}"))
}

fn history() -> ServerEvent {
    serde_json::from_value(json!({
        "type":"history", "id":1, "session_id":SID, "provider_name":"serverless",
        "messages":[{"role":"user", "content":"first"},{"role":"assistant","content":"confirmed answer"}],
        "mcp_servers":[], "skills":[], "server_has_update":false
    })).unwrap()
}

#[test]
fn delayed_reply_needs_both_session_ids_and_a_current_witness_at_both_checks() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _env = crate::env::EnvVarGuard::set("JCODE_HOME", home.path());
    let mut app = fixture();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut remote = RemoteConnection::dummy();
        remote.mark_history_loaded();
        remote.set_session_id(SID.into());
        let (read, _write) = remote.take_dummy_peer().unwrap().into_split();
        let mut lines = BufReader::new(read).lines();
        // Neither knowing the channel shape nor having a loaded app suffices.
        assert!(!handle_server_event(&mut app, refresh(), &mut remote));
        assert!(!handle_server_event(
            &mut app,
            notice(format!("hosted-status/{SID}")),
            &mut remote
        ));
        write_witness(Some(WITNESS), false);
        remote.set_session_id(OTHER.into());
        assert!(!handle_server_event(&mut app, refresh(), &mut remote));
        remote.set_session_id(SID.into());
        app.remote_session_id = Some(OTHER.into());
        assert!(!handle_server_event(&mut app, refresh(), &mut remote));
        app.remote_session_id = Some(SID.into());
        app.is_processing = true;
        assert!(!handle_server_event(&mut app, refresh(), &mut remote));
        app.is_processing = false;
        assert!(!handle_server_event(
            &mut app,
            notice(format!("hosted-history/{SID}/{TURN}")),
            &mut remote
        ));
        assert!(app.idle_hibernation.hosted_refresh.is_none());
        assert!(handle_server_event(&mut app, refresh(), &mut remote));
        remote.set_session_id(OTHER.into());
        assert!(!take_hosted_refresh(&mut app, &remote));
        remote.set_session_id(SID.into());
        assert!(handle_server_event(&mut app, refresh(), &mut remote));
        write_witness(Some(TURN), false);
        assert!(!take_hosted_refresh(&mut app, &remote));
        write_witness(Some(WITNESS), false);
        for _ in 0..2 {
            assert!(handle_server_event(&mut app, refresh(), &mut remote));
        }
        assert!(remote.has_loaded_history());
        assert!(
            !app.display_messages()
                .iter()
                .any(|row| row.content.contains("unauthenticated"))
        );
        super::super::handle_tick(&mut app, &mut remote).await;
        assert!(!remote.has_loaded_history());
        // A loaded connection also does its normal account poll on tick.
        loop {
            let line = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            match serde_json::from_str::<Request>(&line).unwrap() {
                Request::GetHistory { .. } => break,
                Request::AccountUsage { .. } => continue,
                _ => panic!("unexpected control or turn: {line}"),
            }
        }
        handle_server_event(&mut app, history(), &mut remote);
        assert!(remote.has_loaded_history());
        assert!(!handle_server_event(&mut app, refresh(), &mut remote));
        assert_eq!(
            app.display_messages()
                .iter()
                .filter(|row| row.content == "confirmed answer")
                .count(),
            1
        );
        assert_eq!(app.input, "unsubmitted draft");
        assert_eq!(app.cursor_pos, 3);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), lines.next_line())
                .await
                .is_err()
        );
    });
}

#[test]
fn serverless_reconnect_accepts_fresh_history_and_ignores_reload_directives() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _env = crate::env::EnvVarGuard::set("JCODE_HOME", home.path());
    let mut app = fixture();
    app.push_display_message(DisplayMessage::system("old display"));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut remote = RemoteConnection::dummy();
        let mut state = RemoteRunState {
            reconnect_attempts: 1,
            ..Default::default()
        };
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        handle_post_connect(&mut app, &mut terminal, &mut remote, &mut state, Some(SID))
            .await
            .unwrap();
        assert!(
            !remote.has_loaded_history(),
            "old display must not suppress recovered history"
        );
        let mut old_daemon = history();
        let ServerEvent::History {
            was_interrupted, ..
        } = &mut old_daemon
        else {
            unreachable!()
        };
        *was_interrupted = Some(true);
        handle_server_event(&mut app, old_daemon, &mut remote);
        assert!(
            app.display_messages()
                .iter()
                .any(|row| row.content == "confirmed answer")
        );
        let directive = ReloadContext::recovery_directive(None, true, "", None).unwrap();
        assert!(!queue_reload_continuation_once(
            &mut app,
            SID,
            directive,
            "must not run"
        ));
        assert!(app.hidden_queued_system_messages.is_empty());
        assert!(!app.reload_recovery_dispatch_pending);
        assert_eq!(app.input, "unsubmitted draft");
    });
}

#[test]
fn delayed_unknown_warning_comes_from_the_receipt_not_notification_text() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _env = crate::env::EnvVarGuard::set("JCODE_HOME", home.path());
    let mut app = fixture();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut remote = RemoteConnection::dummy();
        remote.set_session_id(SID.into());
        handle_server_event(&mut app, history(), &mut remote);
        write_witness(Some(WITNESS), true);
        let before = app.display_messages().len();
        assert!(!handle_server_event(
            &mut app,
            notice(format!("hosted-status/{SID}")),
            &mut remote
        ));
        assert!(handle_server_event(&mut app, refresh(), &mut remote));
        assert_eq!(app.display_messages().len(), before);
        super::super::handle_tick(&mut app, &mut remote).await;
        assert!(!remote.has_loaded_history());
        handle_server_event(&mut app, history(), &mut remote);
        assert!(
            app.display_messages()
                .last()
                .unwrap()
                .content
                .contains(CODE)
        );
        assert_eq!(app.input, "unsubmitted draft");
        assert_eq!(app.cursor_pos, 3);
    });
}

#[test]
fn only_a_live_plain_enter_can_acknowledge_the_exact_local_challenge() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _env = crate::env::EnvVarGuard::set("JCODE_HOME", home.path());
    let mut app = fixture();
    write_witness(None, true);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut remote = RemoteConnection::dummy();
        remote.set_session_id(SID.into());
        let (read, _write) = remote.take_dummy_peer().unwrap().into_split();
        let mut lines = BufReader::new(read).lines();
        handle_server_event(&mut app, history(), &mut remote);
        let command = format!("/acknowledge-turn {CODE}");
        assert!(app.display_messages().iter().any(|row| row.content.contains(&command)));
        assert_eq!(app.input, "unsubmitted draft");
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        app.input = "/acknowledge-turn ffffffffffff".into();
        handle_remote_key_event(&mut app, enter, &mut remote).await.unwrap();
        app.input = command.clone();
        super::super::handle_disconnected_key_event(&mut app, enter).unwrap();
        assert!(app.queued_messages.is_empty());
        app.is_replay = true;
        handle_remote_key_event(&mut app, enter, &mut remote).await.unwrap();
        app.is_replay = false;
        app.submit_input_on_startup = true;
        handle_remote_key_event(&mut app, enter, &mut remote).await.unwrap();
        app.submit_input_on_startup = false;
        handle_remote_key_event(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT), &mut remote).await.unwrap();
        handle_remote_key(&mut app, KeyCode::Enter, KeyModifiers::NONE, &mut remote).await.unwrap();
        handle_remote_key_event(&mut app, KeyEvent { kind: KeyEventKind::Repeat, ..enter }, &mut remote).await.unwrap();
        remote.set_session_id(OTHER.into());
        handle_remote_key_event(&mut app, enter, &mut remote).await.unwrap();
        remote.set_session_id(SID.into());
        app.is_processing = true;
        handle_remote_key_event(&mut app, enter, &mut remote).await.unwrap();
        app.is_processing = false;
        assert_eq!(app.input, command);
        assert!(tokio::time::timeout(Duration::from_millis(20), lines.next_line()).await.is_err());
        handle_remote_key_event(&mut app, enter, &mut remote).await.unwrap();
        let line = tokio::time::timeout(Duration::from_secs(2), lines.next_line()).await.unwrap().unwrap().unwrap();
        assert!(matches!(serde_json::from_str::<Request>(&line).unwrap(), Request::RuntimeCommand {command, args, ..} if command == "acknowledge_turn" && args == [SID, CODE]));
        assert!(app.input.is_empty());
        assert!(!app.is_processing);
        assert_eq!(crate::serverless_client::unknown_turn_code(SID).as_deref(), Some(CODE), "only the daemon may lift the fence");
    });
}
