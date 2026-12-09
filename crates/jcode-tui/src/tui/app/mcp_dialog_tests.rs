//! Purpose: drive native MCP controls, ownership boundaries and the actual local manager.
use super::*;
use crate::tui::app::tests::create_test_app;
use crate::tui::backend::RemoteRead;
use serde_json::json;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};

fn remote_app() -> App {
    let mut app = create_test_app();
    app.is_remote = true;
    app.onboarding_startup_checked = true;
    app.set_remote_prompt_history_session("mcp-owner");
    app
}

fn data() -> Value {
    json!({"servers":[{"name":"exact ' 界 server", "status":"connected", "configured":true,
        "enabled":false,"transport":"stdio","source":"host","scope":"user","tools":[]}],"project_approval":null})
}

fn screen(app: &App) -> String {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 16)).unwrap();
    terminal
        .draw(|frame| app.dialog.as_ref().unwrap().render(frame, frame.area()))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

fn result(id: u64) -> ServerEvent {
    ServerEvent::RuntimeCommandResult {
        id,
        command: "mcp".into(),
        data: data(),
        message: "Host MCP state".into(),
    }
}

fn pong(id: u64, supported: bool) -> ServerEvent {
    serde_json::from_value(json!({"type":"pong","id":id,"capabilities":if supported {vec!["runtime_commands","mcp_management"]} else {vec!["runtime_commands"]}})).unwrap()
}

async fn request(reader: &mut (impl AsyncBufRead + Unpin)) -> Value {
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

async fn deliver(
    app: &mut App,
    remote: &mut RemoteConnection,
    writer: &mut (impl AsyncWrite + Unpin),
    event: ServerEvent,
) {
    writer
        .write_all(crate::protocol::encode_event(&event).as_bytes())
        .await
        .unwrap();
    let event = match tokio::time::timeout(Duration::from_secs(2), remote.next_event())
        .await
        .unwrap()
    {
        RemoteRead::Event(event) => event,
        other => panic!("expected MCP event: {other:?}"),
    };
    crate::tui::app::remote::handle_server_event(app, event, remote);
}

#[test]
fn mcp_native_wire_gates_capability_and_preserves_chat_and_exact_action_identity() {
    let mut app = remote_app();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut remote = RemoteConnection::dummy();
            let peer = remote.take_dummy_peer().unwrap();
            let (reader, mut writer) = peer.into_split();
            let mut reader = BufReader::new(reader);
            app.input = "draft 界".into();
            app.cursor_pos = 3;
            app.pasted_contents = vec!["long draft paste".into()];
            app.is_processing = true;
            app.pending_turn = true;
            app.current_message_id = Some(444);
            app.replace_streaming_text("partial".into());
            let activity = app.last_stream_activity;
            assert!(app.handle_mcp_command("/mcp"));
            app.dispatch_mcp_control(&mut remote).await;
            let ping = request(&mut reader).await;
            assert_eq!(ping["type"], "ping");
            deliver(
                &mut app,
                &mut remote,
                &mut writer,
                pong(ping["id"].as_u64().unwrap(), true),
            )
            .await;
            app.dispatch_mcp_control(&mut remote).await;
            let inspect = request(&mut reader).await;
            assert_eq!(inspect["type"], "runtime_command");
            assert_eq!(inspect["command"], "mcp");
            assert_eq!(inspect["args"], json!([]));
            let id = inspect["id"].as_u64().unwrap();
            deliver(&mut app, &mut remote, &mut writer, ServerEvent::Ack { id }).await;
            assert!(app.tasks_ui.mcp.pending.is_some());
            deliver(&mut app, &mut remote, &mut writer, result(id)).await;
            let rendered = screen(&app);
            assert!(rendered.contains("exact ' 界") && rendered.contains("server"));
            assert_eq!((&*app.input, app.cursor_pos), ("draft 界", 3));
            assert_eq!(app.pasted_contents, ["long draft paste"]);
            assert!(app.is_processing && app.pending_turn);
            assert_eq!(app.current_message_id, Some(444));
            assert_eq!(app.streaming_text(), "partial");
            assert_eq!(app.last_stream_activity, activity);
            app.handle_dialog_key_remote(KeyCode::Home, KeyModifiers::NONE, &mut remote)
                .await;
            app.handle_dialog_key_remote(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
                .await;
            app.handle_dialog_key_remote(KeyCode::Tab, KeyModifiers::NONE, &mut remote)
                .await;
            app.handle_dialog_key_remote(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
                .await;
            app.close_dialog();
            app.dispatch_mcp_control(&mut remote).await;
            let action = request(&mut reader).await;
            assert_eq!(action["args"], json!(["disconnect", "exact ' 界 server"]));
            deliver(
                &mut app,
                &mut remote,
                &mut writer,
                result(action["id"].as_u64().unwrap()),
            )
            .await;
            assert!(app.dialog.is_none());
            assert!(app.tasks_ui.mcp.pending.is_none());
            assert!(app.is_processing);
        });
}

#[test]
fn mcp_unsupported_capability_never_sends_management_or_falls_back_to_chat() {
    let cases: Vec<_> = [
        json!([]),
        json!(["runtime_commands"]),
        json!(["mcp_management"]),
    ]
    .into_iter()
    .map(|capabilities| (remote_app(), capabilities))
    .collect();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for (mut app, capabilities) in cases {
                let mut remote = RemoteConnection::dummy();
                let peer = remote.take_dummy_peer().unwrap();
                let (reader, mut writer) = peer.into_split();
                let mut reader = BufReader::new(reader);
                app.handle_mcp_command("/mcp");
                app.dispatch_mcp_control(&mut remote).await;
                let ping = request(&mut reader).await;
                let event = serde_json::from_value(
                    json!({"type":"pong","id":ping["id"],"capabilities":capabilities}),
                )
                .unwrap();
                deliver(&mut app, &mut remote, &mut writer, event).await;
                assert!(!app.dispatch_mcp_control(&mut remote).await);
                assert!(screen(&app).contains("does not support MCP management"));
                assert!(app.tasks_ui.mcp.pending.is_none() && app.tasks_ui.mcp.queued.is_none());
                assert!(!app.pending_turn);
                let mut line = String::new();
                assert!(
                    tokio::time::timeout(Duration::from_millis(50), reader.read_line(&mut line))
                        .await
                        .is_err(),
                    "unexpected wire request: {line}"
                );
            }
        });
}

#[test]
fn mcp_scoped_unrelated_and_duplicate_terminals_cannot_finish_another_owner() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let mut app = remote_app();
    let mut remote = RemoteConnection::dummy();
    app.handle_mcp_command("/mcp");
    app.tasks_ui.mcp.queued = None;
    app.tasks_ui.mcp.pending = Some(Pending {
        id: 7,
        owner: "mcp-owner".into(),
        capabilities: false,
        started: Instant::now(),
        warned: false,
    });
    crate::tui::app::remote::handle_server_event(
        &mut app,
        ServerEvent::TurnStarted {
            identity: crate::protocol::TurnIdentity {
                runtime_generation: "generation".into(),
                turn_id: 2,
            },
        },
        &mut remote,
    );
    let scoped = ServerEvent::TurnEvent {
        identity: crate::protocol::TurnIdentity {
            runtime_generation: "generation".into(),
            turn_id: 2,
        },
        event: Box::new(result(7)),
    };
    crate::tui::app::remote::handle_server_event(&mut app, scoped, &mut remote);
    assert!(app.tasks_ui.mcp.pending.is_some());
    crate::tui::app::remote::handle_server_event(&mut app, result(8), &mut remote);
    assert!(app.tasks_ui.mcp.pending.is_some());
    crate::tui::app::remote::handle_server_event(&mut app, result(7), &mut remote);
    assert!(app.tasks_ui.mcp.pending.is_none());
    app.is_processing = true;
    app.current_message_id = None;
    for event in [
        ServerEvent::Done { id: 7 },
        ServerEvent::Error {
            id: 7,
            message: "late control".into(),
            retry_after_secs: None,
        },
    ] {
        crate::tui::app::remote::handle_server_event(&mut app, event, &mut remote);
        assert!(app.is_processing);
    }
}

#[test]
fn mcp_session_switch_rejects_old_data_and_preserves_new_inspection_intent() {
    let mut app = remote_app();
    app.handle_mcp_command("/mcp");
    app.tasks_ui.mcp.queued = None;
    app.tasks_ui.mcp.pending = Some(Pending {
        id: 4,
        owner: "mcp-owner".into(),
        capabilities: false,
        started: Instant::now(),
        warned: false,
    });
    app.set_remote_prompt_history_session("new-owner");
    app.handle_mcp_command("/mcp");
    assert_eq!(app.tasks_ui.mcp.queued.as_ref().unwrap().0, "new-owner");
    assert!(app.handle_mcp_event(&result(4)));
    assert!(!screen(&app).contains("exact ' 界 server"));
    assert_eq!(app.tasks_ui.mcp.queued.as_ref().unwrap().0, "new-owner");
    app.tasks_ui.mcp.pending = Some(Pending {
        id: 5,
        owner: "mcp-owner".into(),
        capabilities: true,
        started: Instant::now(),
        warned: false,
    });
    app.handle_mcp_event(&pong(5, true));
    assert_eq!(app.tasks_ui.mcp.queued.as_ref().unwrap().0, "new-owner");
}

#[test]
fn mcp_session_switch_admits_new_inspection_before_old_control_finishes() {
    let mut app = remote_app();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut remote = RemoteConnection::dummy();
            let peer = remote.take_dummy_peer().unwrap();
            let (reader, mut writer) = peer.into_split();
            let mut reader = BufReader::new(reader);
            app.tasks_ui.mcp.supported = Some(true);
            app.tasks_ui.mcp.queued = Some((
                "mcp-owner".into(),
                vec!["reconnect".into(), "slow-server".into()],
            ));
            assert!(app.dispatch_mcp_control(&mut remote).await);
            let accepted = request(&mut reader).await;
            assert_eq!(accepted["command"], "mcp");
            assert_eq!(accepted["args"], json!(["reconnect", "slow-server"]));
            let old_id = accepted["id"].as_u64().unwrap();
            app.handle_mcp_command("/mcp");
            assert!(!app.dispatch_mcp_control(&mut remote).await);
            assert_eq!(app.tasks_ui.mcp.pending.as_ref().unwrap().id, old_id);

            deliver(
                &mut app,
                &mut remote,
                &mut writer,
                ServerEvent::SessionId {
                    session_id: "new-owner".into(),
                },
            )
            .await;
            assert_eq!(app.remote_session_id.as_deref(), Some("new-owner"));
            assert!(app.dialog.is_none());
            app.handle_mcp_command("/mcp");
            assert!(
                app.dispatch_mcp_control(&mut remote).await,
                "a withheld old-session reply must not block the new session"
            );
            let inspect = request(&mut reader).await;
            assert_eq!(inspect["type"], "runtime_command");
            assert_eq!(inspect["command"], "mcp");
            assert_eq!(inspect["args"], json!([]));
            let new_id = inspect["id"].as_u64().unwrap();
            assert_ne!(old_id, new_id);
            // A delayed old control cannot publish into B or retire B's request.
            for event in [result(old_id), ServerEvent::Done { id: old_id }] {
                deliver(&mut app, &mut remote, &mut writer, event).await;
                assert_eq!(app.tasks_ui.mcp.pending.as_ref().unwrap().id, new_id);
                assert!(!screen(&app).contains("exact ' 界 server"));
            }
            deliver(&mut app, &mut remote, &mut writer, result(new_id)).await;
            assert!(app.tasks_ui.mcp.pending.is_none());
            assert!(screen(&app).contains("exact ' 界"));
            assert!(!app.dispatch_mcp_control(&mut remote).await);
            let mut extra = String::new();
            assert!(
                tokio::time::timeout(Duration::from_millis(50), reader.read_line(&mut extra))
                    .await
                    .is_err(),
                "unexpected cancel, replay or extra wire action: {extra}"
            );
        });
}

#[test]
fn mcp_error_timeout_and_reconnect_are_terminal_without_automatic_action_replay() {
    let mut app = remote_app();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut remote = RemoteConnection::dummy();
            app.handle_mcp_command("/mcp");
            app.tasks_ui.mcp.queued = None;
            app.tasks_ui.mcp.pending = Some(Pending {
                id: 3,
                owner: "mcp-owner".into(),
                capabilities: false,
                started: Instant::now() - Duration::from_secs(11),
                warned: false,
            });
            assert!(app.dispatch_mcp_control(&mut remote).await);
            assert!(app.tasks_ui.mcp.pending.is_some());
            assert!(app.tasks_ui.mcp.queued.is_none());
            assert!(screen(&app).contains("unconfirmed"));
            assert!(!app.dispatch_mcp_control(&mut remote).await);
            app.reset_mcp_connection();
            assert!(app.tasks_ui.mcp.pending.is_none());
            assert!(app.tasks_ui.mcp.queued.is_none());
            assert!(screen(&app).contains("Connection changed"));
            app.tasks_ui.mcp.pending = Some(Pending {
                id: 6,
                owner: "mcp-owner".into(),
                capabilities: true,
                started: Instant::now(),
                warned: false,
            });
            app.tasks_ui.mcp.queued = Some(("mcp-owner".into(), Vec::new()));
            app.handle_mcp_event(&ServerEvent::Error {
                id: 6,
                message: "unsupported".into(),
                retry_after_secs: None,
            });
            assert!(app.tasks_ui.mcp.pending.is_none() && app.tasks_ui.mcp.queued.is_none());
        });
}

#[test]
fn mcp_local_controls_inspect_the_apps_actual_manager_without_registry_fallback() {
    let mut app = create_test_app();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            app.registry = Registry::empty();
            let config = serde_json::from_value(
                json!({"servers":{"app-only":{"command":"never-executed","disabled":true}}}),
            )
            .unwrap();
            app.mcp_manager = Arc::new(RwLock::new(McpManager::with_config(config)));
            app.input = "draft".into();
            app.cursor_pos = 2;
            assert!(app.handle_mcp_command("/mcp"));
            tokio::time::timeout(Duration::from_secs(2), async {
                while app.tasks_ui.mcp.local.is_some() {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                    app.poll_mcp_local();
                }
            })
            .await
            .unwrap();
            assert!(screen(&app).contains("app-only"));
            assert!(screen(&app).contains("disabled"));
            assert_eq!((&*app.input, app.cursor_pos), ("draft", 2));
            assert!(!app.pending_turn);
        });
}

#[test]
fn mcp_command_intake_retains_images_in_all_modes_and_rejects_replay() {
    for mode in 0..3 {
        let mut app = remote_app();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            app.input = "/mcp".into();
            app.cursor_pos = 4;
            app.pending_images = vec![("image/png".into(), "private-image".into())];
            let images = app.pending_images.clone();
            match mode {
                0 => {
                    app.is_remote = false;
                    app.submit_input();
                }
                1 => {
                    let mut remote = RemoteConnection::dummy();
                    app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
                        .await
                        .unwrap();
                }
                _ => {
                    crate::tui::app::remote::handle_disconnected_key(
                        &mut app,
                        KeyCode::Enter,
                        KeyModifiers::NONE,
                    )
                    .unwrap();
                }
            }
            assert_eq!(app.pending_images, images, "mode={mode}");
            assert!(app.input.contains("/mcp"));
            assert!(app.dialog.is_none());
            assert!(!app.submit_input_on_startup);
        });
    }
    let mut app = create_test_app();
    app.runtime_mode = AppRuntimeMode::Replay;
    assert!(app.handle_mcp_command("/mcp"));
    assert!(app.tasks_ui.mcp.local.is_none());
    assert!(app.dialog.is_none());
    assert!(!app.handle_mcp_command("/mcp-custom"));
    assert!(app.handle_mcp_command("/mcp reconnect"));
    assert!(app.dialog.is_none());
}

#[test]
fn mcp_ssh_controls_never_start_a_laptop_manager_or_open_authentication() {
    if crate::tui::app::commands_dispatch::ssh_test_runs_in_child(
        "mcp_ssh_controls_never_start_a_laptop_manager_or_open_authentication",
    ) {
        return;
    }
    let mut app = remote_app();
    assert!(crate::tui::is_ssh_remote());
    app.is_remote = false;
    assert!(app.handle_mcp_command("/mcp"));
    assert!(app.tasks_ui.mcp.local.is_none());
    assert_eq!(
        app.tasks_ui.mcp.queued.as_ref().unwrap().1,
        Vec::<String>::new()
    );
}

#[test]
fn mcp_busy_enter_uses_inspection_control_instead_of_prompt_or_deferred_command() {
    let mut app = remote_app();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut remote = RemoteConnection::dummy();
            remote.mark_history_loaded();
            let peer = remote.take_dummy_peer().unwrap();
            let (reader, _writer) = peer.into_split();
            let mut reader = BufReader::new(reader);
            app.is_processing = true;
            app.current_message_id = Some(444);
            app.pending_turn = true;
            app.input = "/mcp".into();
            app.cursor_pos = 4;
            app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
                .await
                .unwrap();
            assert!(app.dialog.as_ref().is_some_and(Dialog::is_mcp));
            assert!(app.queued_messages.is_empty() && app.queued_commands.is_empty());
            assert!(app.is_processing && app.pending_turn);
            assert_eq!(app.current_message_id, Some(444));
            app.dispatch_mcp_control(&mut remote).await;
            assert_eq!(request(&mut reader).await["type"], "ping");
        });
}

#[test]
fn mcp_known_session_switch_blocks_opening_and_already_queued_controls() {
    let mut idle = create_test_app();
    idle.suspend_prompt_history_for_request(43, Some("target"), true);
    idle.force_full_repaint = false;
    assert!(!idle.poll_mcp_local());
    assert!(
        !idle.force_full_repaint,
        "an idle MCP poll cannot claim another UI's switch"
    );
    let mut app = remote_app();
    app.suspend_prompt_history_for_request(44, Some("target"), true);
    assert!(app.handle_mcp_command("/mcp"));
    assert!(app.dialog.is_none() && app.tasks_ui.mcp.queued.is_none());
    app.cancel_prompt_history_switch();
    app.handle_mcp_command("/mcp");
    app.tasks_ui.mcp.queued.as_mut().unwrap().1 =
        vec!["disconnect".into(), "exact ' 界 server".into()];
    app.suspend_prompt_history_for_request(45, Some("target"), true);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut remote = RemoteConnection::dummy();
            assert!(app.dispatch_mcp_control(&mut remote).await);
            assert!(app.tasks_ui.mcp.queued.is_none() && app.tasks_ui.mcp.pending.is_none());
        });
}
