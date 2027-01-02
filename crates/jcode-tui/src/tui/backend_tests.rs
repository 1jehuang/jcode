use super::*;
use std::time::Duration;

#[tokio::test]
async fn hosted_reload_only_confirms_the_target_history_and_replays_it_in_order() -> Result<()> {
    use serde_json::json;
    let exact = json!({"type":"history","id":7,"session_id":"expected","messages":[]});
    let mut partial = exact.clone();
    partial["messages_base_count"] = json!(3);
    for (reply, ok) in [
        (json!(null), false),
        (
            json!({"type":"error","id":7,"message":"not available"}),
            false,
        ),
        (
            json!({"type":"history","id":1,"session_id":"expected","messages":[]}),
            false,
        ),
        (
            json!({"type":"history","id":7,"session_id":"other","messages":[]}),
            false,
        ),
        (partial, false),
        (exact, true),
    ] {
        let mut remote = RemoteConnection::dummy();
        let mut peer = remote.take_dummy_peer().unwrap();
        peer.write_all(b"{\"type\":\"ack\",\"id\":7}\n").await?;
        if !reply.is_null() {
            peer.write_all(format!("{reply}\n").as_bytes()).await?;
        }
        peer.shutdown().await?;
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            remote.confirm_relay_handoff(7, "expected"),
        )
        .await?;
        assert_eq!(result.is_ok(), ok, "{reply}");
        if ok {
            assert!(matches!(
                remote.next_event().await,
                RemoteRead::Event(ServerEvent::Ack { id: 7 })
            ));
            assert!(matches!(
                remote.next_event().await,
                RemoteRead::Event(ServerEvent::History { id: 7, .. })
            ));
            assert!(matches!(
                remote.next_event().await,
                RemoteRead::Disconnected(_)
            ));
        }
    }
    Ok(())
}

fn initial_model_reply(id: u64, error: Option<&str>) -> ServerEvent {
    ServerEvent::ModelChanged {
        id,
        model: "fixture-model".into(),
        provider_name: Some("serverless".into()),
        context_window: None,
        error: error.map(str::to_owned),
        resolved_credential: None,
        provider_oauth_email: None,
        provider_oauth_account_label: None,
        reasoning_effort: None,
    }
}

#[tokio::test]
async fn initial_model_waits_for_its_own_ack_and_replays_bootstrap_in_order() -> Result<()> {
    let mut remote = RemoteConnection::dummy();
    let (reader, mut writer) = remote.take_dummy_peer().unwrap().into_split();
    let mut reader = BufReader::new(reader);
    let peer = async {
        let mut line = String::new();
        reader.read_line(&mut line).await?;
        let Request::SetModel { id, model } = serde_json::from_str(&line)? else {
            panic!("missing initial model request");
        };
        assert_eq!(model, "fixture-model");
        for event in [
            initial_model_reply(0, None), // resume sync, not a pin
            ServerEvent::Done { id: 99 },
            initial_model_reply(id, None),
            ServerEvent::Done { id: 100 },
        ] {
            writer
                .write_all(crate::protocol::encode_event(&event).as_bytes())
                .await?;
        }
        Ok::<_, anyhow::Error>(id)
    };
    let (id, ()) = tokio::try_join!(peer, remote.confirm_initial_model("fixture-model"))?;
    assert!(matches!(
        remote.next_event().await,
        RemoteRead::Event(ServerEvent::ModelChanged { id: 0, .. })
    ));
    assert!(matches!(
        remote.next_event().await,
        RemoteRead::Event(ServerEvent::Done { id: 99 })
    ));
    assert!(
        matches!(remote.next_event().await, RemoteRead::Event(ServerEvent::ModelChanged { id: actual, .. }) if actual == id)
    );
    assert!(matches!(
        remote.next_event().await,
        RemoteRead::Event(ServerEvent::Done { id: 100 })
    ));
    Ok(())
}

#[tokio::test]
async fn initial_model_never_accepts_an_unrelated_ack_on_failure() -> Result<()> {
    for rejection in [true, false] {
        let mut remote = RemoteConnection::dummy();
        let (_reader, mut writer) = remote.take_dummy_peer().unwrap().into_split();
        let id = remote.next_request_id_for_test();
        writer
            .write_all(crate::protocol::encode_event(&initial_model_reply(0, None)).as_bytes())
            .await?;
        if rejection {
            writer
                .write_all(
                    crate::protocol::encode_event(&initial_model_reply(id, Some("invalid route")))
                        .as_bytes(),
                )
                .await?;
        }
        writer.shutdown().await?;
        let error = remote
            .confirm_initial_model("wrong")
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(if rejection {
                "invalid route"
            } else {
                "Disconnected"
            }),
            "{error}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn local_tool_registration_requires_ack_and_rejection_allows_retry() {
    let mut remote = RemoteConnection::dummy();
    remote
        .configure_cloud_tools(Default::default())
        .await
        .unwrap();
    let first = remote.local_tools_request.unwrap().0;
    assert!(!remote.jarvis_tools_configured);
    assert_eq!(remote.finish_local_tools_request(first + 1, true), None);
    assert_eq!(remote.local_tools_request, Some((first, false)));
    assert_eq!(remote.finish_local_tools_request(first, false), Some(false));
    assert!(remote.local_tools_request.is_none());
    assert!(!remote.jarvis_tools_configured);
    remote
        .configure_cloud_tools(Default::default())
        .await
        .unwrap();
    let second = remote.local_tools_request.unwrap().0;
    assert_ne!(first, second);
    assert_eq!(remote.finish_local_tools_request(first, true), None);
    assert_eq!(remote.finish_local_tools_request(second, true), Some(false));
    assert!(remote.local_tools_request.is_none());
}

#[tokio::test]
async fn jarvis_session_switch_clears_old_tool_capability_before_resume() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote.take_dummy_peer().unwrap();
    let (reader, _writer) = peer.into_split();
    let mut reader = BufReader::new(reader);
    remote.session_id = Some("old-jarvis-session".into());
    remote.jarvis_tools_configured = true;
    remote.resume_session("next-session").await.unwrap();
    assert!(!remote.jarvis_tools_configured);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let Request::ConfigureTools { tools, .. } = serde_json::from_str(&line).unwrap() else {
        panic!("Expected capability cleanup before resume");
    };
    assert!(tools.custom.is_empty());
    assert!(tools.enabled.is_none());
    assert!(tools.disabled.is_empty());
    line.clear();
    reader.read_line(&mut line).await.unwrap();
    assert!(
        matches!(serde_json::from_str::<Request>(&line).unwrap(), Request::ResumeSession { session_id, .. } if session_id == "next-session")
    );
}

#[tokio::test]
async fn jarvis_configuration_resets_only_when_session_changes() {
    let mut remote = RemoteConnection::dummy();
    remote.set_session_id("same-session".into());
    remote.jarvis_tools_configured = true;
    remote.set_session_id("same-session".into());
    assert!(remote.jarvis_tools_configured);
    remote.set_session_id("different-session".into());
    assert!(!remote.jarvis_tools_configured);
}

#[test]
fn recent_history_negotiation_preserves_local_verified_prefix() {
    let base = HistoryBase {
        count: 7,
        fingerprint: 123,
        images_fingerprint: Some(456),
        recent_messages: None,
    };
    let local = subscribe_history_base(Some(base), false).unwrap();
    assert_eq!(local.count, 7);
    assert_eq!(local.fingerprint, 123);
    let remote = subscribe_history_base(Some(base), true).unwrap();
    assert_eq!(remote.count, 0);
    assert_eq!(remote.recent_messages, Some(128));
    assert!(subscribe_history_base(None, false).is_none());
    assert_eq!(
        subscribe_history_base(None, true).unwrap().recent_messages,
        Some(128)
    );
}

#[tokio::test]
async fn recent_history_page_request_explicitly_selects_normal_transcript() {
    let mut remote = RemoteConnection::dummy();
    let id = remote.get_compacted_history(192, true).await.unwrap();
    let peer = remote._dummy_peer.as_ref().unwrap();
    peer.readable().await.unwrap();
    let mut bytes = [0; 256];
    let count = peer.try_read(&mut bytes).unwrap();
    assert!(
        matches!(serde_json::from_slice::<Request>(&bytes[..count]).unwrap(),
        Request::GetCompactedHistory { id: actual, visible_messages: 192, recent_history: true } if actual == id)
    );
}

#[tokio::test]
async fn slow_usage_hydration_does_not_block_subscribe_or_async_runtime() {
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let hydration = RemoteConnection::spawn_usage_hydration(move || {
        started_tx.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        false
    });
    started_rx.await.unwrap();
    let remote = RemoteConnection::dummy();
    let peer = remote._dummy_peer.as_ref().unwrap();
    let start = Instant::now();
    let result = tokio::time::timeout(Duration::from_millis(250), async {
        remote
            .send_request(Request::GetHistory { id: 9 })
            .await
            .unwrap();
        let mut bytes = [0; 256];
        peer.readable().await.unwrap();
        let count = peer.try_read(&mut bytes).unwrap();
        assert!(matches!(
            serde_json::from_slice::<Request>(&bytes[..count]).unwrap(),
            Request::GetHistory { id: 9 }
        ));
    })
    .await;
    let elapsed = start.elapsed();
    release_tx.send(()).unwrap();
    hydration.await.unwrap();
    result.expect("quota disk reads must not delay bootstrap requests");
    eprintln!(
        "bootstrap while snapshot read blocked: {}us",
        elapsed.as_micros()
    );
}

#[test]
fn measure_local_quota_hydration_cost() {
    let socket = server::socket_path();
    let started = Instant::now();
    let imported = crate::usage::hydrate_remote_account_usage(&socket);
    eprintln!(
        "local quota hydration: {}us, imported={imported}",
        started.elapsed().as_micros()
    );
}

#[tokio::test]
async fn ssh_readiness_waits_for_daemon_and_preserves_buffered_events() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote.take_dummy_peer().unwrap();
    let (reader, mut writer) = peer.into_split();
    let (ready, released) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let mut reader = BufReader::new(reader);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let Request::Ping { id } = serde_json::from_str(&line).unwrap() else {
            panic!("readiness must precede Subscribe");
        };
        released.await.unwrap();
        writer
            .write_all(
                format!(
                    "{{\"type\":\"pong\",\"id\":{id},\"native_ssh_protocol\":1}}\nnext-event\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    {
        let readiness = remote.verify_ssh_ready(Duration::from_secs(1));
        tokio::pin!(readiness);
        assert!(
            tokio::time::timeout(Duration::from_millis(5), &mut readiness)
                .await
                .is_err()
        );
        ready.send(()).unwrap();
        readiness.await.unwrap();
    }
    assert!(remote.session_id.is_none());
    let mut next = String::new();
    remote.reader.read_line(&mut next).await.unwrap();
    assert_eq!(next, "next-event\n");
    server.await.unwrap();
}

#[tokio::test]
async fn ssh_readiness_rejects_locally_accepted_but_closed_adapter() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote.take_dummy_peer().unwrap();
    let server = tokio::spawn(async move {
        let mut reader = BufReader::new(peer);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        // Simulate the adapter discovering a failed ProxyCommand handshake.
    });
    assert!(
        remote
            .verify_ssh_ready(Duration::from_secs(1))
            .await
            .is_err()
    );
    server.await.unwrap();
}

#[tokio::test]
async fn ssh_readiness_times_out_without_remote_reply() {
    let mut remote = RemoteConnection::dummy();
    let _peer = remote.take_dummy_peer().unwrap();
    let error = remote
        .verify_ssh_ready(Duration::from_millis(10))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("timed out"));
}

#[tokio::test]
async fn ssh_readiness_rejects_wrong_id_old_protocol_and_oversized_reply() {
    for reply in [
        "{\"type\":\"pong\",\"id\":0,\"native_ssh_protocol\":1}\n".to_string(),
        "{\"type\":\"pong\",\"id\":42}\n".to_string(),
        "x".repeat(8193),
    ] {
        let mut remote = RemoteConnection::dummy();
        remote.next_request_id = 42;
        let peer = remote.take_dummy_peer().unwrap();
        let (reader, mut writer) = peer.into_split();
        let server = tokio::spawn(async move {
            let mut reader = BufReader::new(reader);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            writer.write_all(reply.as_bytes()).await.unwrap();
        });
        assert!(
            remote
                .verify_ssh_ready(Duration::from_secs(1))
                .await
                .is_err()
        );
        server.await.unwrap();
    }
}

#[tokio::test]
async fn runtime_command_writes_control_request_without_prompt() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote.take_dummy_peer().unwrap();
    let (reader, _writer) = peer.into_split();
    let mut reader = BufReader::new(reader);
    let args = vec!["set".to_string(), "model with spaces".to_string()];
    let id = remote
        .runtime_command("subagent_model", args.clone())
        .await
        .unwrap();
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(1), reader.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let request: Request = serde_json::from_str(&line).unwrap();
    assert!(
        matches!(request, Request::RuntimeCommand { id: wire_id, command, args: wire_args }
        if wire_id == id && command == "subagent_model" && wire_args == args)
    );
    assert_eq!(remote.next_request_id_for_test(), id + 1);
    assert!(remote.control_done_ids.lock().unwrap().is_empty());
    line.clear();
    assert!(
        tokio::time::timeout(Duration::from_millis(10), reader.read_line(&mut line))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn cloud_session_switch_revokes_and_aborts_before_request() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote.take_dummy_peer().unwrap();
    let (reader, _writer) = peer.into_split();
    let mut reader = BufReader::new(reader);
    remote.session_id = Some("old".into());
    let live = Arc::new(std::sync::atomic::AtomicBool::new(true));
    remote.bind_cloud_authority(&live);
    let callback = tokio::spawn(std::future::pending::<()>());
    remote.track_cloud_callback(&callback);
    remote.resume_session("new").await.unwrap();
    assert!(!live.load(std::sync::atomic::Ordering::SeqCst));
    assert!(callback.await.unwrap_err().is_cancelled());
    for kind in ["configure_tools", "resume_session"] {
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["type"], kind);
    }
}

#[tokio::test]
async fn cloud_clear_revokes_before_new_conversation() {
    let mut remote = RemoteConnection::dummy();
    let live = Arc::new(std::sync::atomic::AtomicBool::new(true));
    remote.bind_cloud_authority(&live);
    remote.clear().await.unwrap();
    assert!(!live.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test]
async fn cloud_configuration_is_written_before_message() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote.take_dummy_peer().unwrap();
    let (reader, _writer) = peer.into_split();
    let mut reader = BufReader::new(reader);
    remote
        .configure_cloud_tools(crate::protocol::SessionToolConfig::default())
        .await
        .unwrap();
    remote.send_message("continue".into()).await.unwrap();
    for kind in ["configure_tools", "message"] {
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["type"], kind);
    }
}

#[tokio::test]
async fn cloud_expiry_revokes_without_midturn_protocol_write() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote.take_dummy_peer().unwrap();
    let (reader, _writer) = peer.into_split();
    let mut reader = BufReader::new(reader);
    let live = Arc::new(std::sync::atomic::AtomicBool::new(true));
    RemoteConnection::cloud_expiry_revoke(live.clone(), tokio::time::Instant::now())
        .await
        .unwrap();
    assert!(!live.load(std::sync::atomic::Ordering::SeqCst));
    let mut line = String::new();
    assert!(
        tokio::time::timeout(Duration::from_millis(10), reader.read_line(&mut line))
            .await
            .is_err()
    );
}

#[test]
fn account_usage_poll_is_immediate_then_throttled() {
    let now = Instant::now();
    let focused = account_usage_poll_interval(true);
    assert!(account_usage_poll_due(None, now, focused));
    assert!(!account_usage_poll_due(Some(now), now, focused));
    assert!(!account_usage_poll_due(
        Some(now),
        now + Duration::from_secs(29),
        focused
    ));
    assert!(account_usage_poll_due(
        Some(now),
        now + Duration::from_secs(30),
        focused
    ));
}

#[test]
fn account_usage_poll_is_slow_unfocused_and_catches_up_on_focus() {
    let now = Instant::now();
    let unfocused = account_usage_poll_interval(false);
    // A window that has never polled still gets its first snapshot.
    assert!(account_usage_poll_due(None, now, unfocused));
    let later = now + Duration::from_secs(120);
    assert!(!account_usage_poll_due(Some(now), later, unfocused));
    // The same elapsed time is overdue the moment the window is focused.
    assert!(account_usage_poll_due(
        Some(now),
        later,
        account_usage_poll_interval(true)
    ));
    assert!(account_usage_poll_due(
        Some(now),
        now + Duration::from_secs(300),
        unfocused
    ));
}

#[tokio::test]
async fn account_usage_poll_sends_once_and_filters_control_done() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote.take_dummy_peer().unwrap();
    let (reader, _writer) = peer.into_split();
    let mut reader = BufReader::new(reader);
    remote.poll_account_usage().await.unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let request: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(request["type"], "account_usage");
    let id = request["id"].as_u64().unwrap();
    let next_id = remote.next_request_id;
    remote.poll_account_usage().await.unwrap();
    assert_eq!(remote.next_request_id, next_id);
    let mut stray = 0;
    let done = serde_json::to_vec(&ServerEvent::Done { id }).unwrap();
    assert!(matches!(
        remote.classify_protocol_line(&done, &mut stray),
        LineOutcome::Skip
    ));
}

#[tokio::test]
async fn route_selection_wire_distinguishes_manual_retry_from_automatic_failover() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote.take_dummy_peer().unwrap();
    let (reader, _writer) = peer.into_split();
    let mut reader = BufReader::new(reader);
    let selection = crate::provider::RouteSelection {
        model: "gpt-test".into(),
        runtime_key: jcode_provider_core::RuntimeKey::OpenAIOAuth,
        api_method: "openai-oauth@openai-fox".into(),
        provider_label: "OpenAI".into(),
        detail: String::new(),
    };
    remote.set_route_selection(selection.clone()).await.unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let manual: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(manual["type"], "set_route");
    assert!(manual.get("automatic_failover").is_none());
    assert!(manual.get("retry_failed_input").is_none());
    remote
        .set_route_selection_with_retry(selection.clone(), true)
        .await
        .unwrap();
    line.clear();
    reader.read_line(&mut line).await.unwrap();
    let retry: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(retry["type"], "set_route");
    assert!(retry.get("automatic_failover").is_none());
    assert_eq!(retry["retry_failed_input"], true);
    remote
        .set_route_selection_for_failover(selection)
        .await
        .unwrap();
    line.clear();
    reader.read_line(&mut line).await.unwrap();
    let automatic: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(automatic["type"], "set_route");
    assert_eq!(automatic["automatic_failover"], true);
    assert!(automatic.get("retry_failed_input").is_none());
}

#[tokio::test]
async fn detached_auth_changed_notification_does_not_wait_for_writer_lock() {
    let mut remote = RemoteConnection::dummy();
    let writer = remote.writer();
    let _guard = writer.lock().await;

    let start = Instant::now();
    remote.notify_auth_changed_detached();
    let elapsed = start.elapsed();

    assert!(
        elapsed < Duration::from_millis(50),
        "detached notify_auth_changed should return immediately, took {:?}",
        elapsed
    );
    assert_eq!(remote.next_request_id, 2);
}

#[tokio::test]
async fn native_resume_filters_duplicate_control_done_but_preserves_turn_done() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote.take_dummy_peer().unwrap();
    let (reader, mut writer) = peer.into_split();
    let mut reader = BufReader::new(reader);
    remote.resume_session("running-session").await.unwrap();
    let mut request = String::new();
    reader.read_line(&mut request).await.unwrap();
    let id = match serde_json::from_str::<Request>(&request).unwrap() {
        Request::ResumeSession { id, .. } => id,
        other => panic!("expected resume, got {other:?}"),
    };
    writer.write_all(format!(
        "{{\"type\":\"done\",\"id\":{id}}}\n{{\"type\":\"done\",\"id\":{id}}}\n{{\"type\":\"text_delta\",\"text\":\"Still working\"}}\n{{\"type\":\"done\",\"id\":44}}\n"
    ).as_bytes()).await.unwrap();
    assert!(matches!(remote.next_event().await,
        RemoteRead::Event(ServerEvent::TextDelta { text }) if text == "Still working"));
    assert!(matches!(
        remote.next_event().await,
        RemoteRead::Event(ServerEvent::Done { id: 44 })
    ));

    // An ordinary Message's Done still completes normally on this client.
    let message_id = remote.send_message("next turn".to_string()).await.unwrap();
    writer
        .write_all(format!("{{\"type\":\"done\",\"id\":{message_id}}}\n").as_bytes())
        .await
        .unwrap();
    assert!(matches!(remote.next_event().await,
        RemoteRead::Event(ServerEvent::Done { id }) if id == message_id));
}

#[tokio::test]
async fn explicit_resume_rearms_history_replay_without_appending_locally() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote
        ._dummy_peer
        .take()
        .expect("dummy remote should retain peer stream");
    let (reader, _writer) = peer.into_split();
    let mut reader = BufReader::new(reader);
    remote.mark_history_loaded();

    remote
        .resume_session("session_orphaned_after_reload")
        .await
        .expect("resume request should send");

    assert!(
        !remote.has_loaded_history(),
        "target persisted History must not be mistaken for the source session's replay"
    );
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .await
        .expect("resume request should be readable by peer");
    assert!(matches!(
        serde_json::from_str::<Request>(&line).expect("resume request should deserialize"),
        Request::ResumeSession { session_id, .. }
            if session_id == "session_orphaned_after_reload"
    ));
}

#[tokio::test]
async fn detached_auth_changed_notification_sends_provider_hint() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote
        ._dummy_peer
        .take()
        .expect("dummy remote should retain peer stream");
    let (reader, _writer) = peer.into_split();
    let mut reader = BufReader::new(reader);

    remote.notify_auth_changed_for_provider_detached(Some("azure-openai"));

    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(1), reader.read_line(&mut line))
        .await
        .expect("auth changed request should be sent before timeout")
        .expect("auth changed request should be readable by peer");

    assert_eq!(remote.next_request_id, 2);
    assert!(matches!(
        serde_json::from_str::<Request>(&line).expect("auth changed request should deserialize"),
        Request::NotifyAuthChanged {
            id: 1,
            provider: Some(provider),
            auth: None,
            prefer_strongest: false,
        } if provider == "azure-openai"
    ));
}

#[tokio::test]
async fn next_event_skips_stray_non_json_lines_before_valid_event() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote
        ._dummy_peer
        .take()
        .expect("dummy remote should retain peer stream");
    let (_reader, mut writer) = peer.into_split();

    writer
        .write_all(b"raw tool output leaked onto protocol\n")
        .await
        .expect("stray line should write");
    writer
        .write_all(crate::protocol::encode_event(&ServerEvent::Done { id: 7 }).as_bytes())
        .await
        .expect("valid event should write");

    match remote.next_event().await {
        RemoteRead::Event(ServerEvent::Done { id }) => assert_eq!(id, 7),
        other => panic!("expected Done event after stray line, got {other:?}"),
    }
}

/// Regression for issue #422: a single corrupt frame (e.g. the tail half of
/// a split multi-megabyte event, or an event variant this client build does
/// not know) must not permanently kill the session. The client should skip
/// the bad line, resync on the next newline, and deliver the next valid
/// event.
#[tokio::test]
async fn next_event_skips_corrupt_json_frame_and_recovers() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote
        ._dummy_peer
        .take()
        .expect("dummy remote should retain peer stream");
    let (_reader, mut writer) = peer.into_split();

    // Corrupt JSON that passes the '{' prefix check but fails to parse.
    writer
        .write_all(b"{\"type\":\"done\",\"id\":\n")
        .await
        .expect("corrupt frame should write");
    // Valid JSON that is not a ServerEvent (unknown variant / wrong shape).
    writer
        .write_all(b"{\"type\":\"event_from_a_newer_server_version\"}\n")
        .await
        .expect("unknown-variant frame should write");
    writer
        .write_all(crate::protocol::encode_event(&ServerEvent::Done { id: 9 }).as_bytes())
        .await
        .expect("valid event should write");

    match remote.next_event().await {
        RemoteRead::Event(ServerEvent::Done { id }) => assert_eq!(id, 9),
        other => panic!("expected Done event after corrupt frames, got {other:?}"),
    }
}

/// A stream that keeps failing to parse (real protocol/version mismatch)
/// must still disconnect once the stray-line budget is exhausted, instead
/// of spinning forever.
#[tokio::test]
async fn next_event_disconnects_after_too_many_corrupt_json_frames() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote
        ._dummy_peer
        .take()
        .expect("dummy remote should retain peer stream");
    let (_reader, mut writer) = peer.into_split();

    for _ in 0..MAX_STRAY_REMOTE_PROTOCOL_LINES {
        writer
            .write_all(b"{\"not\":\"a server event\"}\n")
            .await
            .expect("corrupt frame should write");
    }

    match remote.next_event().await {
        RemoteRead::Disconnected(RemoteDisconnectReason::Protocol(message)) => {
            assert!(
                message.contains("too many unparseable protocol lines"),
                "unexpected protocol disconnect message: {message}"
            );
        }
        other => panic!("expected protocol disconnect after budget exhaustion, got {other:?}"),
    }
}

#[tokio::test]
async fn clear_sends_clear_request_to_remote_server() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote
        ._dummy_peer
        .take()
        .expect("dummy remote should retain peer stream");
    let (reader, _writer) = peer.into_split();
    let mut reader = BufReader::new(reader);

    let request_id = remote.clear().await.expect("clear request should send");

    let mut line = String::new();
    reader
        .read_line(&mut line)
        .await
        .expect("clear request should be readable by peer");
    assert_eq!(request_id, 1);
    assert_eq!(remote.next_request_id, 2);
    assert!(matches!(
        serde_json::from_str::<Request>(&line).expect("clear request should deserialize"),
        Request::Clear { id: 1 }
    ));
}

/// Regression test for the "stuck on loading session…" bug.
///
/// `next_event` runs as a branch in the client `tokio::select!`. If it were
/// not cancellation safe, a large `History` payload that is mid-read when a
/// peer branch (redraw tick, terminal event) wins the race would lose the
/// bytes already consumed from the socket and desync the protocol stream.
/// Here we cancel `next_event` repeatedly while a large event is still
/// streaming in, then confirm the event is delivered intact.
#[tokio::test]
async fn next_event_is_cancellation_safe_for_large_payloads() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote
        ._dummy_peer
        .take()
        .expect("dummy remote should retain peer stream");
    let (_reader, mut writer) = peer.into_split();

    // A History-sized payload: a single string field large enough to span
    // many socket reads, mimicking the multi-megabyte base64 image data
    // carried by a real `History` event for an image-bearing session.
    let big_text = "x".repeat(2 * 1024 * 1024);
    let event = ServerEvent::StatusDetail {
        detail: big_text.clone(),
    };
    let encoded = crate::protocol::encode_event(&event);
    let encoded_len = encoded.len();

    // Feed the encoded event in small chunks from a background task, so the
    // reader sees a partially-available line for most of the test.
    let writer_task = tokio::spawn(async move {
        for chunk in encoded.as_bytes().chunks(4096) {
            writer
                .write_all(chunk)
                .await
                .expect("chunk should write to peer");
            // Yield so the reader gets a chance to observe a partial line.
            tokio::task::yield_now().await;
        }
    });

    // Repeatedly start and immediately cancel `next_event` (the `select!`
    // peer "wins" via a zero-delay timeout) until the full line arrives.
    let event = loop {
        tokio::select! {
            biased;
            read = remote.next_event() => break read,
            _ = tokio::time::sleep(Duration::from_micros(50)) => {
                // Cancellation point: the in-flight `next_event` future is
                // dropped here. A cancellation-unsafe reader would lose
                // buffered bytes and never reassemble the event.
            }
        }
    };

    writer_task.await.expect("writer task should finish");

    match event {
        RemoteRead::Event(ServerEvent::StatusDetail { detail }) => {
            assert_eq!(
                detail.len(),
                big_text.len(),
                "large payload must survive repeated cancellations intact"
            );
            assert!(detail.bytes().all(|b| b == b'x'));
        }
        other => panic!("expected intact event after cancellations, got {other:?}"),
    }
    assert_eq!(
        remote.protocol_bytes_scanned, encoded_len,
        "fragmented frame assembly must inspect each protocol byte exactly once"
    );
}

/// A single logical event split across multiple socket writes (no trailing
/// newline until the end) must be reassembled into one event.
#[tokio::test]
async fn next_event_reassembles_event_split_across_reads() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote
        ._dummy_peer
        .take()
        .expect("dummy remote should retain peer stream");
    let (_reader, mut writer) = peer.into_split();

    let encoded = crate::protocol::encode_event(&ServerEvent::Done { id: 9 });
    let bytes = encoded.as_bytes();
    let mid = bytes.len() / 2;
    writer
        .write_all(&bytes[..mid])
        .await
        .expect("first half should write");
    // Give the reader a chance to observe the partial line.
    tokio::task::yield_now().await;
    writer
        .write_all(&bytes[mid..])
        .await
        .expect("second half should write");

    match remote.next_event().await {
        RemoteRead::Event(ServerEvent::Done { id }) => assert_eq!(id, 9),
        other => panic!("expected reassembled Done event, got {other:?}"),
    }
}

/// Two events delivered back-to-back in a single socket write must both be
/// returned, with the second served from the buffer without another read.
#[tokio::test]
async fn next_event_serves_multiple_buffered_events() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote
        ._dummy_peer
        .take()
        .expect("dummy remote should retain peer stream");
    let (_reader, mut writer) = peer.into_split();

    let mut payload = crate::protocol::encode_event(&ServerEvent::Done { id: 1 });
    payload.push_str(&crate::protocol::encode_event(&ServerEvent::Done { id: 2 }));
    writer
        .write_all(payload.as_bytes())
        .await
        .expect("both events should write in one chunk");
    drop(writer);

    match remote.next_event().await {
        RemoteRead::Event(ServerEvent::Done { id }) => assert_eq!(id, 1),
        other => panic!("expected first Done event, got {other:?}"),
    }
    match remote.next_event().await {
        RemoteRead::Event(ServerEvent::Done { id }) => assert_eq!(id, 2),
        other => panic!("expected second Done event, got {other:?}"),
    }
}

/// A single multi-megabyte protocol line (e.g. a `History` event with
/// embedded images) must not pin its full capacity inside the persistent
/// `read_buffer` for the rest of the connection. Once the line drains, the
/// buffer shrinks back to a bounded size, preserving any partial remainder.
#[tokio::test]
async fn take_buffered_line_shrinks_oversized_read_buffer() {
    let mut remote = RemoteConnection::dummy();
    let large_len = 4 * 1024 * 1024;
    remote.read_buffer.resize(large_len, b'x');
    remote.read_buffer.push(b'\n');
    // Trailing partial fragment of the next line must survive the shrink.
    remote.read_buffer.extend_from_slice(b"{\"partial");
    assert!(remote.read_buffer.capacity() > READ_BUFFER_SHRINK_THRESHOLD);

    let len = remote
        .take_buffered_line(|conn, line| {
            assert_eq!(line.as_ptr(), conn.read_buffer.as_ptr());
            line.len()
        })
        .expect("large buffered line should be returned");
    assert_eq!(len, large_len);
    assert_eq!(remote.read_buffer, b"{\"partial");
    assert!(
        remote.read_buffer.capacity() <= READ_BUFFER_RETAIN_CAPACITY,
        "read_buffer should shrink after a large line drains, capacity={}",
        remote.read_buffer.capacity()
    );
}

/// Steady-state streaming buffers (small capacity) must never shrink, so
/// normal traffic does not thrash between grow and shrink reallocations.
#[tokio::test]
async fn take_buffered_line_keeps_capacity_for_small_buffers() {
    let mut remote = RemoteConnection::dummy();
    remote.read_buffer.reserve(32 * 1024);
    let capacity = remote.read_buffer.capacity();
    remote.read_buffer.extend_from_slice(b"hello\n");

    remote
        .take_buffered_line(|_, line| assert_eq!(line, b"hello"))
        .expect("buffered line should be returned");
    assert_eq!(
        remote.read_buffer.capacity(),
        capacity,
        "small read_buffer must retain its capacity"
    );
}

/// While a large backlog is still buffered (buffer mostly full), capacity
/// is retained so draining the remaining lines does not reallocate. Only
/// once the backlog empties out does the buffer shrink.
#[tokio::test]
async fn take_buffered_line_keeps_capacity_while_backlog_remains() {
    let mut remote = RemoteConnection::dummy();
    let line_len = 1024 * 1024;
    for _ in 0..3 {
        let start = remote.read_buffer.len();
        remote.read_buffer.resize(start + line_len, b'y');
        remote.read_buffer.push(b'\n');
    }
    let capacity = remote.read_buffer.capacity();

    remote
        .take_buffered_line(|_, line| assert_eq!(line.len(), line_len))
        .expect("first buffered line should be returned");
    assert_eq!(
        remote.read_buffer.capacity(),
        capacity,
        "capacity must be retained while a large backlog remains buffered"
    );

    for _ in 0..2 {
        remote
            .take_buffered_line(|_, line| assert_eq!(line.len(), line_len))
            .expect("a buffered line should be returned");
    }
    assert!(
        remote.read_buffer.capacity() <= READ_BUFFER_RETAIN_CAPACITY,
        "read_buffer should shrink once the backlog drains, capacity={}",
        remote.read_buffer.capacity()
    );
}

#[tokio::test]
async fn next_event_consumes_bad_bytes_and_preserves_the_following_frame() {
    let mut remote = RemoteConnection::dummy();
    remote.read_buffer = vec![0xff; READ_BUFFER_SHRINK_THRESHOLD - 1];
    remote.read_buffer.push(b'\n');
    remote
        .read_buffer
        .extend_from_slice(crate::protocol::encode_event(&ServerEvent::Done { id: 50 }).as_bytes());
    assert!(matches!(
        remote.next_event().await,
        RemoteRead::Event(ServerEvent::Done { id: 50 })
    ));
    assert!(remote.read_buffer.is_empty());
    assert!(remote.read_buffer.capacity() <= READ_BUFFER_RETAIN_CAPACITY);
}

#[test]
fn remote_protocol_frame_limit_rejects_oversize_and_overflow() {
    assert!(!remote_protocol_frame_exceeds_limit(
        MAX_REMOTE_PROTOCOL_FRAME_BYTES - 1,
        1,
    ));
    assert!(remote_protocol_frame_exceeds_limit(
        MAX_REMOTE_PROTOCOL_FRAME_BYTES,
        1,
    ));
    assert!(remote_protocol_frame_exceeds_limit(usize::MAX, 1));
}

#[tokio::test]
async fn request_send_does_not_block_ui_when_server_stops_reading() {
    // Regression: the TUI awaited socket writes inline, so when the daemon's
    // receive buffer filled while it was blocked writing to us, the UI loop
    // stopped reading and both ends deadlocked (frozen session).
    let mut remote = RemoteConnection::dummy();
    let writer = remote.writer();
    let _guard = writer.lock().await;

    let result = tokio::time::timeout(Duration::from_secs(1), async {
        for _ in 0..64 {
            remote.request_todos().await.expect("queued");
        }
    })
    .await;
    assert!(
        result.is_ok(),
        "request sends must not wait on the socket writer"
    );
}

#[tokio::test]
async fn focus_is_reported_once_per_change_and_only_to_servers_that_accept_it() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote.take_dummy_peer().unwrap();
    let (reader, _writer) = peer.into_split();
    let mut reader = BufReader::new(reader);

    // An older server never advertises the capability and would answer the
    // request with an error, so nothing may be sent to it.
    remote.sync_focus(false, false).await;
    remote.note_server_capabilities(&["session_tools".to_string()]);
    remote.sync_focus(false, false).await;
    // Stream keepalive Pongs carry no capabilities and must not unset support.
    remote.note_server_capabilities(&[crate::protocol::CLIENT_FOCUS_CAPABILITY.to_string()]);
    remote.note_server_capabilities(&[]);

    remote.sync_focus(false, false).await;
    remote.sync_focus(false, false).await;
    // Going out of sight is a change worth one report, and so is coming back.
    remote.sync_focus(false, true).await;
    remote.sync_focus(false, true).await;
    remote.sync_focus(false, false).await;
    remote.sync_focus(true, false).await;
    // A focused window is never reported hidden, whatever a stale probe says.
    remote.sync_focus(true, true).await;
    let marker = remote.request_todos().await.unwrap();

    let mut seen = Vec::new();
    loop {
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
            .await
            .expect("request arrives")
            .unwrap();
        match serde_json::from_str::<Request>(&line).unwrap() {
            Request::ClientFocus {
                focused, hidden, ..
            } => seen.push((focused, hidden)),
            Request::GetTodos { id } if id == marker => break,
            other => panic!("unexpected request {other:?}"),
        }
    }
    assert_eq!(
        seen,
        vec![(false, false), (false, true), (false, false), (true, false)]
    );
}

impl RemoteConnection {
    pub(in crate::tui) fn expire_composer_focus_for_test(&mut self) {
        *self.composer_focus_after.as_mut().expect("loaded History") = Instant::now();
    }
}

#[tokio::test]
async fn hosted_composer_focus_is_bounded_and_capability_gated() -> Result<()> {
    let mut remote = RemoteConnection::dummy();
    let (reader, _writer) = remote.take_dummy_peer().unwrap().into_split();
    let mut lines = BufReader::new(reader).lines();
    remote.set_session_id("hosted".into());
    remote.mark_history_loaded();
    remote.expire_composer_focus_for_test();
    remote.note_server_capabilities(&["session_tools".into()]);
    remote.sync_focus(true, false).await;
    remote.hint_hosted_composer_activity();
    remote.note_server_capabilities(&[crate::protocol::CLIENT_FOCUS_CAPABILITY.into()]);
    remote.hint_hosted_composer_activity(); // Nothing reported yet.
    remote.sync_focus(false, true).await;
    remote.hint_hosted_composer_activity(); // Do not manufacture focus.
    remote.sync_focus(true, false).await;
    remote.hint_hosted_composer_activity(); // Normal focus just warmed it.
    assert_eq!(remote.next_request_id, 3);

    // The hint must not queue behind a stalled writer or spend its cooldown.
    let writer = remote.writer();
    let blocked = writer.lock().await;
    let pending = remote.enqueue_outbound(Vec::new())?;
    remote.expire_composer_focus_for_test();
    remote.hint_hosted_composer_activity();
    assert_eq!(remote.next_request_id, 3);
    drop(blocked);
    pending.await?.unwrap();

    remote.note_server_capabilities(&[]);
    remote.hint_hosted_composer_activity();
    for (id, focused, hidden) in [(1, false, true), (2, true, false), (3, true, false)] {
        let line = tokio::time::timeout(Duration::from_secs(2), lines.next_line()).await??;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line.unwrap())?,
            serde_json::to_value(Request::ClientFocus {
                id,
                focused,
                hidden
            })?
        );
    }
    remote.sync_focus(true, false).await;
    remote.hint_hosted_composer_activity();
    assert_eq!(remote.next_request_id, 4);
    remote.expire_composer_focus_for_test();
    remote.set_session_id("different".into());
    remote.hint_hosted_composer_activity();
    assert_eq!(remote.next_request_id, 4);
    Ok(())
}

#[tokio::test]
async fn decision_response_done_is_filtered_as_control_ack() {
    let mut remote = RemoteConnection::dummy();
    let peer = remote.take_dummy_peer().unwrap();
    let (reader, mut writer) = peer.into_split();
    let mut reader = BufReader::new(reader);

    remote
        .send_decision_response(
            "decision-call-1",
            crate::protocol::DecisionChoice::Option { index: 1 },
        )
        .await
        .unwrap();
    let mut request = String::new();
    reader.read_line(&mut request).await.unwrap();
    let id = match serde_json::from_str::<Request>(&request).unwrap() {
        Request::DecisionResponse { id, .. } => id,
        other => panic!("expected decision response, got {other:?}"),
    };

    writer
        .write_all(
            format!(
                "{{\"type\":\"done\",\"id\":{id}}}\n{{\"type\":\"text_delta\",\"text\":\"Still waiting\"}}\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();

    assert!(matches!(
        remote.next_event().await,
        RemoteRead::Event(ServerEvent::TextDelta { text }) if text == "Still waiting"
    ));
}
