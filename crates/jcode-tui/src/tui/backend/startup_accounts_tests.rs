use super::*;

async fn request(reader: &mut BufReader<crate::transport::ReadHalf>) -> Request {
    let mut line = String::new();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
            .await
            .unwrap()
            .unwrap()
            > 0
    );
    serde_json::from_str(&line).unwrap()
}
async fn event(writer: &mut WriteHalf, event: &ServerEvent) {
    writer
        .write_all((serde_json::to_string(event).unwrap() + "\n").as_bytes())
        .await
        .unwrap();
}
fn history(id: u64, session: &str, model: &str) -> ServerEvent {
    serde_json::from_value(serde_json::json!({"type":"history", "id":id, "session_id":session, "messages":[], "provider_name":"OpenAI", "provider_model":model})).unwrap()
}
fn control_result(id: u64, attempt: &str, session: Option<&str>, applied: bool) -> ServerEvent {
    ServerEvent::RuntimeCommandResult {
        id,
        command: "ssh_account".into(),
        message: String::new(),
        data: serde_json::json!({
            "startup_account":{"attempt":attempt,"session_id":session,"applied":applied},
            "account_window":{"session_id":session,"model":"new-model","provider":"OpenAI","credential":null,"active_label":null,"route_api_method":null,"provider_key":null,"accounts":{}}
        }),
    }
}
fn connection() -> (
    RemoteConnection,
    BufReader<crate::transport::ReadHalf>,
    WriteHalf,
) {
    let mut remote = RemoteConnection::dummy();
    remote.client_instance_id = Some("bootstrap-client".into());
    let (reader, writer) = remote.take_dummy_peer().unwrap().into_split();
    (remote, BufReader::new(reader), writer)
}

#[tokio::test]
async fn cancelled_capture_resumes_same_attempt_before_first_ack() {
    let startup = StartupAccounts::new(vec!["host-only-label".into()], None);
    let (mut first, mut reader, _writer) = connection();
    assert!(
        tokio::time::timeout(
            Duration::from_millis(20),
            first.capture_startup_accounts(&startup, Some("original-target"))
        )
        .await
        .is_err()
    );
    let Request::RuntimeCommand { args, .. } = request(&mut reader).await else {
        panic!("expected capture")
    };
    assert_eq!(args[0], "startup-capture");
    let captured: StartupAccountRequest = serde_json::from_str(&args[1]).unwrap();
    drop(first);
    let (mut second, mut reader, mut writer) = connection();
    let server = tokio::spawn(async move {
        let Request::RuntimeCommand { id, args, .. } = request(&mut reader).await else {
            panic!("expected resume")
        };
        assert_eq!(args[0], "startup-resume");
        let resumed: StartupAccountRequest = serde_json::from_str(&args[1]).unwrap();
        assert_eq!(resumed, captured);
        event(
            &mut writer,
            &control_result(id, &resumed.attempt, Some("original-target"), false),
        )
        .await;
    });
    let (resumed, target, _) = second
        .capture_startup_accounts(&startup, Some("changed-local-target"))
        .await
        .unwrap();
    assert_eq!(
        resumed.target_session_id.as_deref(),
        Some("original-target")
    );
    assert_eq!(target.as_deref(), Some("original-target"));
    server.await.unwrap();
}

#[tokio::test]
async fn bootstrap_waits_for_apply_then_replays_unrelated_events_and_fresh_history() {
    for resume in [None, Some("host-short-name")] {
        let startup =
            StartupAccounts::new(vec!["host-only-label".into()], Some("new-model".into()));
        let (mut remote, mut reader, mut writer) = connection();
        let (waiting_tx, waiting_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let Request::RuntimeCommand { id, args, .. } = request(&mut reader).await else {
                panic!("capture")
            };
            let captured: StartupAccountRequest = serde_json::from_str(&args[1]).unwrap();
            assert_eq!(captured.target_session_id.as_deref(), resume);
            event(&mut writer, &ServerEvent::Ack { id: 999 }).await;
            event(
                &mut writer,
                &control_result(id, &captured.attempt, resume.map(|_| "host-session"), false),
            )
            .await;
            let Request::GetHistory { id: initial } = request(&mut reader).await else {
                panic!("initial History")
            };
            event(&mut writer, &history(initial, "host-session", "old-model")).await;
            let Request::RuntimeCommand {
                id: apply, args, ..
            } = request(&mut reader).await
            else {
                panic!("apply must precede prompts")
            };
            assert_eq!(args, ["startup-apply", captured.attempt.as_str()]);
            waiting_tx.send(()).unwrap();
            release_rx.await.unwrap();
            event(
                &mut writer,
                &ServerEvent::TextDelta {
                    text: "unrelated-turn-output".into(),
                },
            )
            .await;
            event(
                &mut writer,
                &control_result(apply, &captured.attempt, Some("host-session"), true),
            )
            .await;
            event(&mut writer, &ServerEvent::Done { id: apply }).await;
            let Request::GetHistory { id: refreshed } = request(&mut reader).await else {
                panic!("fresh History must precede prompts")
            };
            event(
                &mut writer,
                &history(refreshed, "host-session", "new-model"),
            )
            .await;
            event(&mut writer, &ServerEvent::Done { id: refreshed }).await;
            let Request::Message { id: prompt, .. } = request(&mut reader).await else {
                panic!("prompt after successful bootstrap")
            };
            event(&mut writer, &ServerEvent::Done { id: 998 }).await;
            event(&mut writer, &ServerEvent::Done { id: prompt }).await;
        });
        let (captured, target, bytes) = remote
            .capture_startup_accounts(&startup, resume)
            .await
            .unwrap();
        assert_eq!(captured.target_session_id.as_deref(), resume);
        let history = remote.startup_control_id();
        remote
            .send_request(Request::GetHistory { id: history })
            .await
            .unwrap();
        {
            let finish = remote.finish_startup_accounts(
                &captured,
                target.as_deref(),
                history - 1,
                history,
                bytes,
            );
            tokio::pin!(finish);
            tokio::select! { result = &mut finish => panic!("bootstrap returned before apply acknowledgement: {result:?}"), _ = waiting_rx => {} }
            release_tx.send(()).unwrap();
            finish.await.unwrap();
        }
        assert_eq!(remote.session_id(), Some("host-session"));
        assert!(matches!(
            remote.next_event().await,
            RemoteRead::Event(ServerEvent::Ack { id: 999 })
        ));
        assert!(
            matches!(remote.next_event().await, RemoteRead::Event(ServerEvent::TextDelta { text }) if text == "unrelated-turn-output")
        );
        assert!(
            matches!(remote.next_event().await, RemoteRead::Event(ServerEvent::History { provider_model:Some(model), .. }) if model == "new-model")
        );
        let prompt = remote
            .send_message("authorized only after confirmation".into())
            .await
            .unwrap();
        assert!(matches!(
            remote.next_event().await,
            RemoteRead::Event(ServerEvent::Done { id: 998 })
        ));
        assert!(
            matches!(remote.next_event().await, RemoteRead::Event(ServerEvent::Done { id }) if id == prompt)
        );
        server.await.unwrap();
    }
}

#[tokio::test]
async fn unsupported_host_bad_receipt_or_wrong_target_cannot_reach_apply_or_prompt() {
    for mode in [
        "unsupported",
        "bad-receipt",
        "missing-target",
        "wrong-target",
    ] {
        let startup = StartupAccounts::new(vec!["host-only-label".into()], None);
        let (mut remote, mut reader, mut writer) = connection();
        let server = tokio::spawn(async move {
            let Request::RuntimeCommand { id, args, .. } = request(&mut reader).await else {
                panic!("capture")
            };
            let captured: StartupAccountRequest = serde_json::from_str(&args[1]).unwrap();
            if mode == "unsupported" {
                event(
                    &mut writer,
                    &ServerEvent::Error {
                        id,
                        message: "unknown startup operation".into(),
                        retry_after_secs: None,
                    },
                )
                .await;
            } else if mode == "bad-receipt" {
                event(
                    &mut writer,
                    &control_result(id, "another-attempt", Some("target"), false),
                )
                .await;
            } else if mode == "missing-target" {
                event(
                    &mut writer,
                    &control_result(id, &captured.attempt, None, false),
                )
                .await;
            } else {
                event(
                    &mut writer,
                    &control_result(id, &captured.attempt, Some("target"), false),
                )
                .await;
                let Request::GetHistory { id } = request(&mut reader).await else {
                    panic!("attachment")
                };
                event(&mut writer, &history(id, "unrelated-session", "old-model")).await;
            }
            let mut line = String::new();
            assert!(
                tokio::time::timeout(Duration::from_millis(30), reader.read_line(&mut line))
                    .await
                    .is_err()
            );
        });
        let result = remote
            .capture_startup_accounts(&startup, Some("target"))
            .await;
        if mode == "wrong-target" {
            let (request, target, bytes) = result.unwrap();
            let history = remote.startup_control_id();
            remote
                .send_request(Request::GetHistory { id: history })
                .await
                .unwrap();
            let error = remote
                .finish_startup_accounts(&request, target.as_deref(), history - 1, history, bytes)
                .await
                .unwrap_err();
            assert!(StartupAccounts::is_rejected(&error));
        } else {
            assert!(StartupAccounts::is_rejected(&result.unwrap_err()));
        }
        server.await.unwrap();
    }
    let (mut remote, _, _) = connection();
    let mut bytes = MAX_REMOTE_PROTOCOL_FRAME_BYTES;
    assert!(
        remote
            .buffer_bootstrap_event(ServerEvent::Done { id: 999 }, &mut bytes)
            .is_err()
    );
    assert!(remote.deferred_events.is_empty());
}
