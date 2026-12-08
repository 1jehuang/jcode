use super::*;

#[test]
fn prompt_history_actual_daemon_peer_before_history_keeps_target_owner() {
    use crate::protocol::ServerEvent;
    use crate::tui::app::prompt_history::{history_file_path, load_from_path};
    let trace_dir = tempfile::tempdir().unwrap();
    let trace_path = trace_dir.path().join("daemon-trace.json");
    let home = trace_dir.path().join("home");
    let tmp = trace_dir.path().join("tmp");
    let runtime = trace_dir.path().join("runtime");
    for path in [&home, &tmp, &runtime] {
        std::fs::create_dir(path).unwrap();
    }
    let child = {
        let _environment = crate::storage::lock_test_env();
        let original_home = std::path::PathBuf::from(jcode_env::var_os("HOME").unwrap());
        jcode_env::command("cargo")
        .current_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args(["test", "--locked", "--no-default-features", "-p", "jcode-app-core",
            "--features", "test-support", "--lib", "server::client_session::tests::resume_tests::handle_resume_session_registers_live_events_before_history_replay",
            "--", "--exact", "--test-threads=1"])
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_HOME", jcode_env::var_os("CARGO_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| original_home.join(".cargo")))
        .env("RUSTUP_HOME", jcode_env::var_os("RUSTUP_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| original_home.join(".rustup")))
        .env("HOME", &home).env("JCODE_HOME", home.join("jcode"))
        .env("TMPDIR", &tmp).env("JCODE_RUNTIME_DIR", &runtime).env("JCODE_TEST_SESSION", "1")
        .env("JCODE_TEST_PEER_OWNER_TRACE", &trace_path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn().unwrap()
    };
    let output = child.wait_with_output().unwrap();
    let log = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && log.contains("1 passed; 0 failed"),
        "daemon fixture: {log} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let trace: serde_json::Value =
        serde_json::from_slice(&std::fs::read(trace_path).unwrap()).unwrap();
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let source = "session_restore_temp";
        let target = "session_restore_target";
        let mut app = create_test_app();
        app.is_remote = true;
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.handle_server_event(delta_history_event(source, Vec::new(), None), &mut remote);
        app.prompt_history_scope.persistence_test_enabled = true;
        rt.block_on(app.resume_session(&mut remote, target))
            .unwrap();
        app.handle_server_event(
            serde_json::from_value(trace["peer"].clone()).unwrap(),
            &mut remote,
        );
        assert_eq!(app.remote_session_id.as_deref(), Some(source));
        assert_eq!(
            app.persisted_prompt_history.as_deref().unwrap_or_default(),
            &[] as &[String]
        );
        assert!(
            !app.display_messages
                .iter()
                .any(|row| row.content == "peer-B")
        );
        app.handle_server_event(
            serde_json::from_value(trace["history"].clone()).unwrap(),
            &mut remote,
        );
        app.handle_server_event(ServerEvent::Done { id: 46 }, &mut remote);
        assert_eq!(app.remote_session_id.as_deref(), Some(target));
        assert_eq!(app.merged_prompt_history(), ["peer-B"]);
        app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
        assert_eq!(app.input, "peer-B");
        drop(app);
        assert!(load_from_path(&history_file_path(source).unwrap()).is_empty());
        assert_eq!(
            load_from_path(&history_file_path(target).unwrap()),
            ["peer-B"]
        );
        for (session, expected) in [
            (source, Vec::<String>::new()),
            (target, vec!["peer-B".into()]),
        ] {
            let mut fresh = create_test_app();
            fresh.session.id = session.into();
            fresh.prompt_history_scope.persistence_test_enabled = true;
            assert_eq!(fresh.merged_prompt_history(), expected);
        }
    });
}

fn peer_history(session: &str, prompts: &[&str]) -> crate::protocol::ServerEvent {
    delta_history_event(
        session,
        prompts
            .iter()
            .map(|text| crate::protocol::HistoryMessage {
                role: "user".into(),
                content: (*text).into(),
                tool_calls: None,
                tool_data: None,
                response_stats: None,
            })
            .collect(),
        None,
    )
}

fn owner_peer(owner: Option<&str>, content: &str) -> crate::protocol::ServerEvent {
    serde_json::from_value(
        serde_json::json!({"type":"peer_user_message", "content":content, "session_id":owner}),
    )
    .unwrap()
}

#[test]
fn prompt_history_peer_target_before_ack_and_late_source_stay_isolated() {
    use crate::protocol::{Request, ServerEvent};
    use crate::tui::app::prompt_history::{history_file_path, load_from_path};
    use tokio::io::AsyncBufReadExt;
    for clear in [false, true] {
        for rejected in [false, true] {
            with_temp_jcode_home(|| {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let _guard = rt.enter();
                let mut app = create_test_app();
                app.is_remote = true;
                app.prompt_history_scope.persistence_test_enabled = true;
                let mut remote = crate::tui::backend::RemoteConnection::dummy();
                let mut reader = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
                app.handle_server_event(
                    peer_history("source", &["source-old", "source-newer"]),
                    &mut remote,
                );
                rt.block_on(async {
                    if clear {
                        app.clear_session(&mut remote).await.unwrap();
                    } else {
                        app.resume_session(&mut remote, "target").await.unwrap();
                    }
                });
                let mut line = String::new();
                rt.block_on(reader.read_line(&mut line)).unwrap();
                let id = match serde_json::from_str::<Request>(&line).unwrap() {
                    Request::Clear { id } if clear => id,
                    Request::ResumeSession { id, .. } if !clear => id,
                    other => panic!("unexpected request {other:?}"),
                };
                let before = app
                    .display_messages
                    .iter()
                    .map(|row| row.content.clone())
                    .collect::<Vec<_>>();
                app.handle_server_event(owner_peer(Some("target"), "early-target"), &mut remote);
                assert_eq!(app.remote_session_id.as_deref(), Some("source"));
                assert_eq!(
                    app.display_messages
                        .iter()
                        .map(|row| row.content.clone())
                        .collect::<Vec<_>>(),
                    before
                );
                app.record_prompt_history("local-target");
                let expected_target = if rejected {
                    vec!["early-target"]
                } else if clear {
                    vec!["early-target", "local-target"]
                } else {
                    vec!["restored-target", "early-target", "local-target"]
                };
                let expected_source = if rejected {
                    vec!["source-old", "source-newer", "local-target"]
                } else {
                    vec!["source-newer", "source-old"]
                };
                if rejected {
                    app.handle_server_event(
                        ServerEvent::Error {
                            id,
                            message: "rejected".into(),
                            retry_after_secs: None,
                        },
                        &mut remote,
                    );
                    assert_eq!(app.remote_session_id.as_deref(), Some("source"));
                    assert_eq!(app.merged_prompt_history(), expected_source);
                } else {
                    app.handle_server_event(
                        ServerEvent::SessionId {
                            session_id: "target".into(),
                        },
                        &mut remote,
                    );
                    app.handle_server_event(
                        peer_history("target", if clear { &[] } else { &["restored-target"] }),
                        &mut remote,
                    );
                    assert_eq!(app.merged_prompt_history(), expected_target);
                    let before = app
                        .display_messages
                        .iter()
                        .map(|row| row.content.clone())
                        .collect::<Vec<_>>();
                    app.handle_server_event(owner_peer(Some("source"), "source-old"), &mut remote);
                    assert_eq!(app.remote_session_id.as_deref(), Some("target"));
                    assert_eq!(
                        app.display_messages
                            .iter()
                            .map(|row| row.content.clone())
                            .collect::<Vec<_>>(),
                        before
                    );
                    assert_eq!(app.merged_prompt_history(), expected_target);
                    app.set_remote_prompt_history_session("source");
                    app.replace_display_messages(Vec::new());
                    assert_eq!(app.merged_prompt_history(), expected_source);
                    app.set_remote_prompt_history_session("target");
                    app.replace_display_messages(Vec::new());
                    assert_eq!(app.merged_prompt_history(), expected_target);
                }
                drop(app);
                for (session, expected) in
                    [("source", expected_source), ("target", expected_target)]
                {
                    assert_eq!(
                        load_from_path(&history_file_path(session).unwrap()),
                        expected
                    );
                    let mut fresh = create_test_app();
                    fresh.session.id = session.into();
                    fresh.prompt_history_scope.persistence_test_enabled = true;
                    assert_eq!(fresh.merged_prompt_history(), expected);
                    fresh.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
                    assert_eq!(fresh.input, *expected.last().unwrap());
                }
            });
        }
    }
}

#[test]
fn prompt_history_peer_unrelated_and_ambiguous_frames_never_backfill_active_session() {
    use crate::tui::app::prompt_history::{history_file_path, load_from_path};
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let mut app = create_test_app();
        app.is_remote = true;
        app.prompt_history_scope.persistence_test_enabled = true;
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.handle_server_event(peer_history("active", &["active-only"]), &mut remote);
        let before = app
            .display_messages
            .iter()
            .map(|row| row.content.clone())
            .collect::<Vec<_>>();
        app.handle_server_event(owner_peer(Some("unrelated"), "unrelated-only"), &mut remote);
        let poke = crate::todo::build_auto_poke_message(1);
        app.handle_server_event(owner_peer(Some("unrelated"), &poke), &mut remote);
        for owner in [
            None,
            Some(""),
            Some(".."),
            Some("../../escape"),
            Some("bad\\owner"),
            Some("bad\nowner"),
        ] {
            app.handle_server_event(owner_peer(owner, "ambiguous"), &mut remote);
        }
        app.handle_server_event(
            serde_json::from_str(r#"{"type":"peer_user_message","content":"legacy"}"#).unwrap(),
            &mut remote,
        );
        assert!(app.status_notice.as_ref().is_some_and(|(notice, _)| {
            notice.contains("Update Jcode on the server") && notice.contains("reconnect")
        }));
        assert_eq!(app.remote_session_id.as_deref(), Some("active"));
        assert_eq!(
            app.display_messages
                .iter()
                .map(|row| row.content.clone())
                .collect::<Vec<_>>(),
            before
        );
        assert_eq!(app.merged_prompt_history(), ["active-only"]);
        // A later visible-transcript scan must not turn a rejected peer into a local prompt.
        app.capture_visible_prompt_history();
        app.replace_display_messages(Vec::new());
        assert_eq!(app.merged_prompt_history(), ["active-only"]);
        drop(app);
        assert_eq!(
            load_from_path(&history_file_path("active").unwrap()),
            ["active-only"]
        );
        assert_eq!(
            load_from_path(&history_file_path("unrelated").unwrap()),
            ["unrelated-only"]
        );
        for owner in ["", "..", "../../escape", "bad\\owner", "bad\nowner"] {
            assert!(!history_file_path(owner).unwrap().exists());
        }
        for (session, expected) in [("active", "active-only"), ("unrelated", "unrelated-only")] {
            let mut fresh = create_test_app();
            fresh.session.id = session.into();
            fresh.prompt_history_scope.persistence_test_enabled = true;
            assert_eq!(fresh.merged_prompt_history(), [expected]);
        }
    });
}

#[test]
fn prompt_history_peer_owner_uses_bounded_attachment_memory_without_disk() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();
    let mut app = create_test_app();
    app.is_remote = true;
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.handle_server_event(peer_history("source", &["source-only"]), &mut remote);
    app.handle_server_event(owner_peer(Some("target"), "target-only"), &mut remote);
    assert_eq!(app.merged_prompt_history(), ["source-only"]);
    app.handle_server_event(peer_history("target", &[]), &mut remote);
    assert_eq!(app.merged_prompt_history(), ["target-only"]);
}

#[test]
fn prompt_history_peer_recording_never_binds_the_startup_resume_target() {
    use crate::tui::app::prompt_history::{history_file_path, load_from_path};
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let mut app = create_test_app();
        let source = app.session.id.clone();
        app.prompt_history_scope.persistence_test_enabled = true;
        app.record_prompt_history("source-only");
        app.is_remote = true;
        app.resume_session_id = Some("startup-target".into());
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.handle_server_event(owner_peer(Some(&source), "late-source"), &mut remote);
        assert!(app.remote_session_id.is_none());
        assert_eq!(
            app.persisted_prompt_history.as_deref().unwrap(),
            ["source-only", "late-source"]
        );
        assert!(
            app.display_messages
                .iter()
                .all(|row| row.content != "late-source")
        );
        app.handle_server_event(peer_history("startup-target", &[]), &mut remote);
        assert!(app.merged_prompt_history().is_empty());
        drop(app);
        assert_eq!(
            load_from_path(&history_file_path(&source).unwrap()),
            ["source-only", "late-source"]
        );
        assert!(load_from_path(&history_file_path("startup-target").unwrap()).is_empty());
    });
}

#[test]
fn prompt_history_rejected_switch_restores_source_peer_display_once() {
    use crate::protocol::{Request, ServerEvent};
    use tokio::io::AsyncBufReadExt;
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for clear in [false, true] {
            for rejected in [false, true] {
                let mut app = create_test_app();
                app.is_remote = true;
                app.auto_server_reload = false;
                rt.block_on(async {
                    let mut remote = crate::tui::backend::RemoteConnection::dummy();
                    let mut reader = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
                    app.handle_server_event(peer_history("source", &["source-old"]), &mut remote);
                    if clear {
                        app.clear_session(&mut remote).await.unwrap();
                    } else {
                        app.resume_session(&mut remote, "target").await.unwrap();
                    }
                    let mut line = String::new();
                    reader.read_line(&mut line).await.unwrap();
                    let switch_id = match serde_json::from_str::<Request>(&line).unwrap() {
                        Request::Clear { id } if clear => id,
                        Request::ResumeSession { id, .. } if !clear => id,
                        other => panic!("unexpected switch request {other:?}"),
                    };
                    app.push_display_message(DisplayMessage::system("local-only-notice"));
                    for text in ["source-late", "source-old"] {
                        app.handle_server_event(owner_peer(Some("source"), text), &mut remote);
                    }
                    app.handle_server_event(owner_peer(Some("target"), "target-only"), &mut remote);
                    assert!(
                        app.display_messages()
                            .iter()
                            .all(|row| row.content != "source-late")
                    );
                    app.record_prompt_history("local-target");
                    if rejected {
                        app.handle_server_event(
                            ServerEvent::Error {
                                id: switch_id,
                                message: "switch rejected".into(),
                                retry_after_secs: None,
                            },
                            &mut remote,
                        );
                        assert_eq!(app.remote_session_id.as_deref(), Some("source"));
                        let users = app
                            .display_messages()
                            .iter()
                            .filter(|row| row.role == "user")
                            .map(|row| row.content.as_str())
                            .collect::<Vec<_>>();
                        let expected = if clear {
                            vec!["source-late", "source-old"]
                        } else {
                            vec!["source-old", "source-late", "source-old"]
                        };
                        assert_eq!(users, expected, "source peers disappeared after rejection");
                        assert!(
                            app.display_messages()
                                .iter()
                                .any(|row| row.content == "local-only-notice")
                        );
                        app.cancel_prompt_history_switch();
                        let history_id = remote.request_history().await.unwrap();
                        line.clear();
                        reader.read_line(&mut line).await.unwrap();
                        assert!(matches!(serde_json::from_str::<Request>(&line).unwrap(), Request::GetHistory { id } if id == history_id));
                        let mut history =
                            peer_history("source", &["source-old", "source-late", "source-old"]);
                        if let ServerEvent::History { id, .. } = &mut history {
                            *id = history_id;
                        }
                        app.handle_server_event(history.clone(), &mut remote);
                        app.handle_server_event(history, &mut remote);
                        assert_eq!(
                            app.display_messages()
                                .iter()
                                .filter(|row| row.role == "user")
                                .map(|row| row.content.as_str())
                                .collect::<Vec<_>>(),
                            expected,
                            "History replay must not duplicate deferred source rows"
                        );
                    } else {
                        app.handle_server_event(
                            ServerEvent::SessionId {
                                session_id: "target".into(),
                            },
                            &mut remote,
                        );
                        let mut history =
                            peer_history("target", if clear { &[] } else { &["target-only"] });
                        if let ServerEvent::History { id, .. } = &mut history {
                            *id = switch_id;
                        }
                        app.handle_server_event(history, &mut remote);
                        app.cancel_prompt_history_switch();
                        assert_eq!(
                            app.display_messages()
                                .iter()
                                .filter(|row| row.role == "user")
                                .map(|row| row.content.as_str())
                                .collect::<Vec<_>>(),
                            if clear {
                                Vec::<&str>::new()
                            } else {
                                vec!["target-only"]
                            }
                        );
                    }
                    assert_eq!(app.merged_prompt_history().last().unwrap(), "local-target");
                });
            }
        }
    });
}

#[test]
fn prompt_history_deferred_peer_display_is_bounded_and_connection_owned() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for reset in [false, true] {
        let mut app = create_test_app();
        let _guard = rt.enter();
        app.is_remote = true;
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.handle_server_event(peer_history("source", &[]), &mut remote);
        app.suspend_prompt_history_for_request(77);
        for index in 0..=crate::tui::app::prompt_history::MAX_PERSISTED_PROMPTS {
            app.handle_server_event(
                owner_peer(Some("source"), &format!("deferred-{index}")),
                &mut remote,
            );
        }
        assert!(app.display_messages().is_empty());
        app.record_prompt_history("newer-local-submission");
        if reset {
            let mut state = crate::tui::app::remote::RemoteRunState::default();
            crate::tui::app::remote::handle_disconnect(&mut app, &mut state, None);
        }
        app.cancel_prompt_history_switch();
        assert_eq!(
            app.merged_prompt_history().last().map(String::as_str),
            Some("newer-local-submission"),
            "display replay displaced the newer local submission"
        );
        assert_eq!(
            app.display_messages().iter().filter(|row| row.role == "user").count(),
            if reset {
                0
            } else {
                crate::tui::app::prompt_history::MAX_PERSISTED_PROMPTS
            }
        );
        if !reset {
            assert_eq!(app.display_messages()[0].content, "deferred-1");
        }
    }
}
