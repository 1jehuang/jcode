use super::*;

#[test]
fn prompt_history_live_peer_repeat_survives_restored_history_and_reload() {
    use crate::tui::app::prompt_history::load_from_path;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peer-recall.jsonl");
    let mut app = create_test_app();
    app.is_remote = true;
    app.prompt_history_scope.persistence_test_path = Some(path.clone());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.handle_server_event(
        delta_history_event(
            "peer-recall",
            vec![crate::protocol::HistoryMessage {
                role: "user".into(),
                content: "restored".into(),
                tool_calls: None,
                tool_data: None,
                response_stats: None,
            }],
            None,
        ),
        &mut remote,
    );
    assert_eq!(app.remote_session_id.as_deref(), Some("peer-recall"));
    assert_eq!(app.merged_prompt_history(), ["restored"]);
    for content in ["A", "B", "A"] {
        app.handle_server_event(
            crate::protocol::ServerEvent::PeerUserMessage {
                content: content.into(),
                session_id: Some("peer-recall".into()),
            },
            &mut remote,
        );
    }
    app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
    assert_eq!(app.input, "A");
    assert_eq!(app.merged_prompt_history(), ["restored", "B", "A"]);
    drop(app);
    assert_eq!(load_from_path(&path), ["restored", "B", "A"]);
    drop(guard);
    let mut reopened = create_test_app();
    reopened.session.id = "peer-recall".into();
    reopened.prompt_history_scope.persistence_test_path = Some(path);
    reopened.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
    assert_eq!(reopened.input, "A");
    assert_eq!(reopened.merged_prompt_history(), ["restored", "B", "A"]);
}

fn exercise_peer_prompt_history_switch(clear: bool) {
    use crate::protocol::{Request, ServerEvent};
    use crate::tui::app::prompt_history::load_from_path;
    use tokio::io::AsyncBufReadExt;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for rejected in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.jsonl");
        let target = dir.path().join("target.jsonl");
        let expected_target = if clear {
            vec!["local target submission"]
        } else {
            vec!["target restored", "local target submission"]
        };
        let mut app = create_test_app();
        app.is_remote = true;
        app.prompt_history_scope.persistence_test_path = Some(source.clone());
        rt.block_on(async {
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            let mut reader = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
            let history = |session, texts: &[&str]| {
                delta_history_event(
                    session,
                    texts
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
            };
            app.handle_server_event(history("peer-source", &["peer-A", "peer-B"]), &mut remote);
            assert_eq!(app.merged_prompt_history(), ["peer-A", "peer-B"]);
            if clear {
                app.clear_session(&mut remote).await.unwrap();
            } else {
                app.resume_session(&mut remote, "peer-target")
                    .await
                    .unwrap();
            }
            let mut request = String::new();
            reader.read_line(&mut request).await.unwrap();
            let id = match serde_json::from_str::<Request>(&request).unwrap() {
                Request::Clear { id } if clear => id,
                Request::ResumeSession { id, session_id, .. } if !clear => {
                    assert_eq!(session_id, "peer-target");
                    id
                }
                other => panic!("unexpected switch request: {other:?}"),
            };
            app.handle_server_event(
                serde_json::from_value(serde_json::json!({
                    "type": "peer_user_message", "content": "peer-A", "session_id": "peer-source"
                }))
                .unwrap(),
                &mut remote,
            );
            app.record_prompt_history("local target submission");
            assert!(app.merged_prompt_history().is_empty());
            if rejected {
                app.handle_server_event(
                    ServerEvent::Error {
                        id,
                        message: "switch rejected".into(),
                        retry_after_secs: None,
                    },
                    &mut remote,
                );
                assert_eq!(app.remote_session_id.as_deref(), Some("peer-source"));
                assert_eq!(
                    app.merged_prompt_history(),
                    ["peer-B", "peer-A", "local target submission"]
                );
            } else {
                app.prompt_history_scope.persistence_test_path = Some(target.clone());
                app.handle_server_event(
                    ServerEvent::SessionId {
                        session_id: "peer-target".into(),
                    },
                    &mut remote,
                );
                assert_eq!(app.merged_prompt_history(), ["local target submission"]);
                app.handle_server_event(
                    history(
                        "peer-target",
                        if clear { &[] } else { &["target restored"] },
                    ),
                    &mut remote,
                );
                assert_eq!(app.merged_prompt_history(), expected_target);
                app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
                assert_eq!(app.input, "local target submission");
            }
        });
        drop(app);
        let expected_source = if rejected {
            vec!["peer-B", "peer-A", "local target submission"]
        } else {
            vec!["peer-B", "peer-A"]
        };
        assert_eq!(load_from_path(&source), expected_source);
        if rejected {
            assert!(!target.exists());
        } else {
            assert_eq!(load_from_path(&target), expected_target);
            let mut reopened = create_test_app();
            reopened.session.id = "peer-target".into();
            reopened.prompt_history_scope.persistence_test_path = Some(target);
            assert_eq!(reopened.merged_prompt_history(), expected_target);
            reopened
                .handle_key(KeyCode::Up, KeyModifiers::NONE)
                .unwrap();
            assert_eq!(reopened.input, "local target submission");
        }
        let mut reopened = create_test_app();
        reopened.session.id = "peer-source".into();
        reopened.prompt_history_scope.persistence_test_path = Some(source);
        assert_eq!(reopened.merged_prompt_history(), expected_source);
        reopened
            .handle_key(KeyCode::Up, KeyModifiers::NONE)
            .unwrap();
        assert_eq!(reopened.input, *expected_source.last().unwrap());
    }
}

#[test]
fn prompt_history_peer_stays_with_source_during_resume() {
    exercise_peer_prompt_history_switch(false);
}

#[test]
fn prompt_history_peer_stays_with_source_during_clear() {
    exercise_peer_prompt_history_switch(true);
}

#[path = "../prompt_history_peer_owner.rs"]
mod prompt_history_peer_owner;
