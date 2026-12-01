//! Purpose: Verify that a prompt waits behind a turn the daemon started itself, then runs.
//! Invariants: Protocol fixtures use private streams and never contact a daemon or provider.
//! Outbound module/file tree:
//! src/cli/acp/prompt_queue_tests.rs
//! └── src/cli/acp/mode_permission_tests.rs
//! Inbound consuming file tree:
//! src/cli/acp/prompt_queue_tests.rs
//! └── src/cli/acp/mode_permission_tests.rs
use super::*;

fn busy(id: u64) -> ServerEvent {
    ServerEvent::Error {
        id,
        message: "Already processing a message".into(),
        retry_after_secs: None,
        server_resumes: false,
    }
}

fn text(text: &str) -> ServerEvent {
    ServerEvent::TextDelta { text: text.into() }
}

/// The prompt's message, then its rejection: returns the rejected id.
async fn queued_prompt(daemon: &mut BufReader<ReadHalf>, write: &mut WriteHalf) -> (u64, String) {
    let Request::Message { id, content, .. } = daemon_request(daemon).await else {
        panic!("expected the prompt");
    };
    emit(write, busy(id)).await;
    (id, content)
}

#[tokio::test]
async fn prompt_waits_behind_a_self_started_turn_then_runs() {
    let (runtime, session, mut daemon, mut write, mut output) = fixture();
    let task = prompt(&runtime, &session, "what did the task print?");
    let (rejected, _) = queued_prompt(&mut daemon, &mut write).await;
    // The woken turn keeps streaming to the client while the prompt waits.
    emit(&mut write, text("Background task finished.")).await;
    let woken = acp_output(&mut output, |v| v["method"] == "session/update").await;
    assert_eq!(
        woken["params"]["update"]["content"]["text"],
        "Background task finished."
    );
    emit(&mut write, ServerEvent::Done { id: 900 }).await;
    let Request::Message { id, content, .. } = daemon_request(&mut daemon).await else {
        panic!("the queued prompt is sent again");
    };
    assert_ne!(id, rejected);
    assert_eq!(content, "what did the task print?");
    emit(&mut write, text("It printed bg-done.")).await;
    emit(&mut write, ServerEvent::Done { id }).await;
    task.await.unwrap().unwrap();
    let answer = acp_output(&mut output, |v| v["method"] == "session/update").await;
    assert_eq!(
        answer["params"]["update"]["content"]["text"],
        "It printed bg-done."
    );
    let result = acp_output(&mut output, |v| v["id"] == 1).await;
    assert_eq!(result["result"]["stopReason"], "end_turn");
}

#[tokio::test]
async fn queued_prompt_runs_even_when_the_turn_it_waits_for_fails() {
    let (runtime, session, mut daemon, mut write, mut output) = fixture();
    let task = prompt(&runtime, &session, "continue");
    queued_prompt(&mut daemon, &mut write).await;
    emit(
        &mut write,
        ServerEvent::Error {
            id: 900,
            message: "provider failed".into(),
            retry_after_secs: None,
            server_resumes: false,
        },
    )
    .await;
    let Request::Message { id, .. } = daemon_request(&mut daemon).await else {
        panic!("the queued prompt is sent after the failure");
    };
    emit(&mut write, ServerEvent::Done { id }).await;
    task.await.unwrap().unwrap();
    let result = acp_output(&mut output, |v| v["id"] == 1).await;
    assert_eq!(result["result"]["stopReason"], "end_turn");
}

#[tokio::test]
async fn queued_prompt_is_retried_on_a_timer_without_a_turn_end() {
    let (runtime, session, mut daemon, mut write, mut output) = fixture();
    let task = prompt(&runtime, &session, "hi");
    let (rejected, _) = queued_prompt(&mut daemon, &mut write).await;
    // Still busy at the first retry, accepted at the second.
    let Request::Message { id, .. } = daemon_request(&mut daemon).await else {
        panic!("retried after the backoff");
    };
    assert_ne!(id, rejected);
    emit(&mut write, busy(id)).await;
    let Request::Message { id, .. } = daemon_request(&mut daemon).await else {
        panic!("retried again");
    };
    emit(&mut write, ServerEvent::Done { id }).await;
    task.await.unwrap().unwrap();
    assert_eq!(
        acp_output(&mut output, |v| v["id"] == 1).await["result"]["stopReason"],
        "end_turn"
    );
}

#[tokio::test]
async fn cancel_while_queued_ends_the_prompt_and_leaves_the_daemon_turn_alone() {
    let (runtime, session, mut daemon, mut write, mut output) = fixture();
    runtime
        .sessions
        .lock()
        .await
        .insert("fixture".into(), session.clone());
    let task = prompt(&runtime, &session, "later");
    queued_prompt(&mut daemon, &mut write).await;
    // Let the prompt see the rejection and start waiting.
    tokio::time::sleep(Duration::from_millis(50)).await;
    runtime
        .handle_session_cancel(JsonRpcMessage {
            id: None,
            method: Some("session/cancel".into()),
            params: json!({"sessionId": "fixture"}),
        })
        .await
        .unwrap();
    task.await.unwrap().unwrap();
    let result = acp_output(&mut output, |v| v["id"] == 1).await;
    assert_eq!(result["result"]["stopReason"], "cancelled");
    // No Cancel (which would stop the daemon's own turn) and no resend.
    let mut line = String::new();
    let sent = tokio::time::timeout(Duration::from_millis(600), daemon.read_line(&mut line)).await;
    assert!(sent.is_err(), "unexpected daemon request: {line}");
    assert!(!session.prompt_running.load(Ordering::SeqCst));
    assert!(!session.prompt_queued.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_turn_an_earlier_prompt_left_running_is_not_queued_behind() {
    let (runtime, session, mut daemon, mut write, mut output) = fixture();
    // An earlier prompt here stopped before seeing its turn 5 end.
    session.begin_own_turn(5);
    let task = prompt(&runtime, &session, "again");
    queued_prompt(&mut daemon, &mut write).await;
    task.await.unwrap().unwrap();
    let result = acp_output(&mut output, |v| v["id"] == 1).await;
    assert_eq!(result["error"]["message"], "Already processing a message");

    // Once its end is seen, the next prompt queues normally.
    session.observe_own_turn_end(&ServerEvent::Done { id: 5 });
    assert!(session.begin_own_turn(6).is_none());
}
