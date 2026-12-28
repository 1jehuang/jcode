use super::*;
use crate::protocol::{Request, ServerEvent};
use crate::tui::app::remote::{RemoteEventOutcome, handle_remote_event};
use crate::tui::app::{InputUndoEntry, commands_dispatch, input};
use crate::tui::backend::RemoteRead;
use jcode_env::EnvVarGuard;
use ratatui::{Terminal, backend::TestBackend};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const SID: &str = "session_local_viewer";
const SSH_KEYS: [&str; 4] = [
    "JCODE_SSH_REMOTE",
    "SSH_CONNECTION",
    "SSH_TTY",
    "SSH_CLIENT",
];

fn isolated(test: impl AsyncFnOnce(&mut App, &mut RemoteConnection)) {
    // Socket and SSH settings are process-wide. Never reach a real daemon or
    // let a concurrent local test observe the SSH-mode fixture.
    let thread = std::thread::current();
    if commands_dispatch::ssh_test_runs_in_child(thread.name().unwrap()) {
        return;
    }
    let _local = SSH_KEYS.map(EnvVarGuard::remove);
    let runtime_dir = tempfile::tempdir().unwrap();
    let _runtime_dir = EnvVarGuard::set("JCODE_RUNTIME_DIR", runtime_dir.path());
    let mut app = App::new_for_remote(None);
    app.clear_remote_startup_phase();
    app.bind_remote_session(SID);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut remote = RemoteConnection::dummy();
            remote.client_instance_id = Some(app.remote_client_instance_id.clone());
            remote.set_session_id(SID.to_owned());
            remote.mark_history_loaded();
            test(&mut app, &mut remote).await;
        });
}

fn expires() -> u64 {
    chrono::Utc::now().timestamp_millis() as u64 + 10_000
}

async fn request(app: &mut App, remote: &mut RemoteConnection, sid: &str, expiry: u64) -> bool {
    let event = RemoteRead::Event(ServerEvent::MobileSessionCloseRequested {
        session_id: sid.to_owned(),
        expires_at_ms: expiry,
    });
    dispatch(app, remote, event).await
}

async fn dispatch(app: &mut App, remote: &mut RemoteConnection, event: RemoteRead) -> bool {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let before = remote.next_request_id_for_test();
    let (outcome, redraw) =
        handle_remote_event(app, &mut terminal, remote, &mut Default::default(), event)
            .await
            .unwrap();
    assert_eq!(
        remote.next_request_id_for_test(),
        before,
        "no daemon requests"
    );
    assert!(!redraw);
    assert!(!matches!(outcome, RemoteEventOutcome::Reconnect));
    assert_eq!(app.should_quit, matches!(outcome, RemoteEventOutcome::Quit));
    app.should_quit
}

#[test]
fn expiry_window_is_strictly_positive_and_bounded() {
    for (expiry, expected) in [
        (0, false),
        (99, false),
        (100, false),
        (101, true),
        (15_100, true),
        (15_101, false),
        (u64::MAX, false),
    ] {
        assert_eq!(fresh(expiry, 100), expected, "expiry={expiry}");
    }
}

#[test]
fn only_idle_local_viewer_quits_without_stopping_the_session() {
    isolated(async |app, remote| {
        app.remote_provider_name = Some("serverless".into());
        for key in SSH_KEYS {
            let _ssh = EnvVarGuard::set(key, "remote");
            assert!(!request(app, remote, SID, expires()).await);
        }
        app.is_replay = true;
        assert!(!request(app, remote, SID, expires()).await);
        app.is_replay = false;
        assert!(!request(app, remote, SID, 1).await);
        assert!(!request(app, remote, SID, u64::MAX).await);
        let id = remote.runtime_command("config", vec![]).await.unwrap();
        assert!(!request(app, remote, SID, expires()).await);
        assert!(remote.finish_runtime_command(id));
        assert!(request(app, remote, SID, expires()).await);
        assert_eq!(remote.session_id(), Some(SID));
        assert_eq!(app.remote_session_id.as_deref(), Some(SID));
        assert!(!app.cancel_requested);
        assert!(app.reload_requested.is_none());
        assert!(app.restart_requested.is_none());
    });
}

#[test]
fn old_or_unconfirmed_attachments_cannot_close_the_current_viewer() {
    isolated(async |app, remote| {
        const NEXT: &str = "session_next";
        assert!(!request(app, remote, NEXT, expires()).await);
        app.remote_session_id = None;
        app.resume_session_id = Some(SID.into());
        assert!(!request(app, remote, SID, expires()).await);
        app.bind_remote_session(NEXT);
        assert!(!request(app, remote, SID, expires()).await);
        assert!(!request(app, remote, NEXT, expires()).await);
        app.bind_remote_session(SID);
        let instance = remote.client_instance_id.take();
        assert!(!request(app, remote, SID, expires()).await);
        remote.client_instance_id = Some("other-client".into());
        assert!(!request(app, remote, SID, expires()).await);
        remote.client_instance_id = instance;
        app.workspace_client.queue_resume_session(NEXT.into());
        assert!(!request(app, remote, SID, expires()).await);
        assert_eq!(
            app.workspace_client
                .take_pending_resume_session()
                .as_deref(),
            Some(NEXT)
        );
        remote.resume_session(NEXT).await.unwrap();
        // Both IDs still match the old session until History arrives.
        assert!(!request(app, remote, SID, expires()).await);
        remote.set_session_id(NEXT.into());
        app.bind_remote_session(NEXT);
        assert!(!request(app, remote, NEXT, expires()).await);
        remote.mark_history_loaded();
        assert!(!request(app, remote, SID, expires()).await);
        assert!(request(app, remote, NEXT, expires()).await);
    });
}

#[test]
fn drafts_media_queues_and_pending_turns_veto_without_draining_work() {
    isolated(async |app, remote| {
        // Each field must independently veto an otherwise valid request.
        macro_rules! veto {
            ($field:ident, $value:expr) => {{
                let saved = std::mem::replace(&mut app.$field, $value);
                assert!(
                    !request(app, remote, SID, expires()).await,
                    stringify!($field)
                );
                app.$field = saved;
            }};
        }
        let video = ("video/mp4".to_owned(), "clip".to_owned());
        veto!(input, " \n".into());
        veto!(pasted_contents, vec!["paste".into()]);
        veto!(stashed_input, Some(Default::default()));
        veto!(
            history_draft,
            Some(InputUndoEntry {
                input: "draft".into(),
                cursor_pos: 5,
                file_chips: vec![],
            })
        );
        veto!(
            input_undo_stack,
            vec![InputUndoEntry {
                input: "recover me".into(),
                cursor_pos: 0,
                file_chips: vec![],
            }]
        );
        veto!(pending_images, vec![video.clone()]);
        veto!(detached_images, [(0, video.clone())].into());
        veto!(queued_images, vec![video.clone()]);
        veto!(queued_command_attachments, vec![vec![video.clone()]]);
        veto!(interleave_images, vec![video.clone()]);
        veto!(
            pending_soft_interrupt_images,
            vec![(1, vec![video.clone()])]
        );
        veto!(pending_soft_interrupt_requests, vec![(1, "wait".into())]);
        veto!(pending_soft_interrupts, vec!["queued".into()]);
        veto!(interleave_message, Some("steer".into()));
        veto!(queued_messages, vec!["next".into()]);
        veto!(queued_commands, vec!["/help".into()]);
        veto!(hidden_queued_system_messages, vec!["reminder".into()]);
        let held = || {
            Some(input::PreparedInput {
                raw_input: "held".into(),
                expanded: "held".into(),
                images: vec![],
                file_chips: vec![],
            })
        };
        veto!(pending_prompt_before_history, held());
        veto!(pending_prompt_after_model_switch, held());
        veto!(pending_improve_mode_session, Some(SID.into()));
        veto!(submit_input_on_startup, true);
        veto!(pending_queued_dispatch, true);
        veto!(is_processing, true);
        veto!(status, ProcessingStatus::Sending);
        veto!(current_message_id, Some(3));
        veto!(pending_turn, true);
        veto!(deferred_stream_done_id, Some(5));
        veto!(rate_limit_reset, Some(Instant::now()));
        veto!(processing_started, Some(Instant::now()));
        veto!(remote_model_switch_in_flight, true);
        veto!(dictation_in_flight, true);
        veto!(pending_transfer_request, true);
        veto!(pending_split_request, true);
        app.remote_turn_fence
            .bootstrap(SID.into(), "generation".into(), 3, Some(3));
        assert!(!request(app, remote, SID, expires()).await);
        app.remote_turn_fence = Default::default();
        app.hold_hosted_input("held".into(), vec![video]);
        assert!(!request(app, remote, SID, expires()).await);
        assert_eq!(app.hosted_drafts.len(), 1);
        app.hosted_drafts.clear();
        assert!(request(app, remote, SID, expires()).await);
    });
}

#[test]
fn pending_clipboard_reads_veto_until_the_ui_consumes_every_result() {
    use crate::bus::{ClipboardPasteCompleted, ClipboardPasteContent, ClipboardPasteKind};
    isolated(async |app, remote| {
        let empty = |sid: &str| ClipboardPasteCompleted {
            session_id: sid.into(),
            kind: ClipboardPasteKind::Smart,
            content: ClipboardPasteContent::Empty,
        };
        app.pending_clipboard_pastes = vec![SID.into(), SID.into()];
        assert!(!app.handle_clipboard_paste_completed(empty("unrelated")));
        assert!(app.handle_clipboard_paste_completed(empty(SID)));
        assert!(!request(app, remote, SID, expires()).await);
        assert!(app.handle_clipboard_paste_completed(empty(SID)));
        assert!(request(app, remote, SID, expires()).await);
    });
}

#[test]
fn subscribe_and_resume_advertise_exact_token_only_on_local_terminals() {
    isolated(async |app, _| {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("test.sock");
        let _socket = EnvVarGuard::set("JCODE_SOCKET", &socket);
        let _catalog = EnvVarGuard::remove("JCODE_REMOTE_BOOTSTRAP_MODEL_CATALOG");
        assert_eq!(crate::server::socket_path(), socket);
        #[allow(unused_mut)]
        let mut listener = crate::transport::Listener::bind(&socket).unwrap();
        for key in [Some("JCODE_SSH_REMOTE"), Some("SSH_CONNECTION"), None] {
            let ssh = key.map(|key| EnvVarGuard::set(key, "remote"));
            let client = async {
                let mut connection = RemoteConnection::connect_with_session(
                    None,
                    Some(&app.remote_client_instance_id),
                    false,
                    None,
                    false,
                    None,
                )
                .await
                .unwrap();
                connection.resume_session(SID).await.unwrap();
                connection
            };
            let server = async {
                let (stream, _) = listener.accept().await.unwrap();
                let (reader, mut writer) = stream.into_split();
                let mut lines = BufReader::new(reader).lines();
                let parse = |line: String| serde_json::from_str::<Request>(&line).unwrap();
                if key == Some("JCODE_SSH_REMOTE") {
                    let Request::Ping { id } = parse(lines.next_line().await.unwrap().unwrap())
                    else {
                        panic!("SSH adapter must verify readiness");
                    };
                    writer
                        .write_all(
                            format!(
                                "{{\"type\":\"pong\",\"id\":{id},\"native_ssh_protocol\":1}}\n"
                            )
                            .as_bytes(),
                        )
                        .await
                        .unwrap();
                }
                let expected = key.is_none().then_some("jcode-tui/mobile_session_close_v1");
                let Request::Subscribe { client_name, .. } =
                    parse(lines.next_line().await.unwrap().unwrap())
                else {
                    panic!("missing Subscribe")
                };
                assert_eq!(client_name.as_deref(), expected);
                assert!(matches!(
                    parse(lines.next_line().await.unwrap().unwrap()),
                    Request::GetHistory { .. }
                ));
                let Request::ResumeSession { client_name, .. } =
                    parse(lines.next_line().await.unwrap().unwrap())
                else {
                    panic!("missing ResumeSession")
                };
                assert_eq!(client_name.as_deref(), expected);
                let close = serde_json::json!({
                    "type": "mobile_session_close_requested", "session_id": SID,
                    "expires_at_ms": expires(),
                });
                writer
                    .write_all(format!("{close}\n").as_bytes())
                    .await
                    .unwrap();
            };
            let (mut connection, ()) = tokio::time::timeout(Duration::from_secs(10), async {
                tokio::join!(client, server)
            })
            .await
            .unwrap();
            drop(ssh);
            connection.set_session_id(SID.into());
            connection.mark_history_loaded();
            let event = connection.next_event().await;
            assert_eq!(dispatch(app, &mut connection, event).await, key.is_none());
        }
    });
}
