use super::tests::{STDOUT_SWAP_LOCK, turn_envelope};
use super::*;
use crate::protocol::ServerEvent;
#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use tokio::io::AsyncWriteExt;

#[test]
fn notification_dedupe_distinguishes_headless_worker_sessions() {
    fn worker_notification(session: &str, message: &str) -> ServerEvent {
        ServerEvent::Notification {
            from_session: session.to_string(),
            from_name: None,
            notification_type: crate::protocol::NotificationType::Message {
                scope: Some("background_task".to_string()),
                channel: None,
                tldr: None,
            },
            message: message.to_string(),
        }
    }

    let mut mapper = EventMapper::new("s".into(), AcpProfile::Standard, true, false);
    // Headless workers share a from_name pattern; only from_session tells
    // them apart, so the same report text from two workers must both notify.
    mapper.map_event(worker_notification("session_worker1", "task finished"));
    let second = mapper.map_event(worker_notification("session_worker2", "task finished"));
    assert_eq!(second.len(), 1);
    // A true repeat from the same worker stays deduped.
    let third = mapper.map_event(worker_notification("session_worker2", "task finished"));
    assert!(third.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn wait_loops_forward_swarm_status_updates() {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    // Subagent updates only map when the client advertises subagents.
    let session = DaemonSession::new("session".into(), reader, writer, 1);
    session
        .mapper
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .reconfigure(AcpProfile::Standard, true, true, false, false);
    let (_, mut peer_writer) = peer.into_split();

    let feed = |event: ServerEvent| {
        let mut json = serde_json::to_string(&turn_envelope(event)).unwrap();
        json.push('\n');
        json
    };
    let member = crate::protocol::SwarmMemberStatus {
        session_id: "child-1".to_string(),
        report_back_to_session_id: Some("session".to_string()),
        status: "completed".to_string(),
        task_label: None,
        friendly_name: None,
        detail: None,
        role: None,
        is_headless: None,
        live_attachments: None,
        status_age_secs: None,
        output_tail: None,
        todo_progress: None,
        todo_items: Vec::new(),
        runtime: Default::default(),
    };
    peer_writer
        .write_all(
            feed(ServerEvent::SwarmStatus {
                members: vec![member],
            })
            .as_bytes(),
        )
        .await
        .unwrap();
    peer_writer
        .write_all(feed(ServerEvent::Done { id: 42 }).as_bytes())
        .await
        .unwrap();

    let runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Jcode, None, None);
    let (stdout_reader, stdout_writer) = jcode_sys::pipe().unwrap();
    {
        let _guard = STDOUT_SWAP_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let saved = jcode_sys::dup_stdout().unwrap();
        // SAFETY: fd 1 is our process's own stdout; the saved duplicate keeps
        // it reachable after the test swaps it back.
        jcode_sys::dup2_raw(stdout_writer.as_raw_fd(), 1).unwrap();
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            runtime.wait_for_done(&session, 42),
        )
        .await
        .expect("Done must terminate request waiter");
        // SAFETY: fd 1 is the pipe's write end installed above; restore the
        // original stdout regardless of the wait outcome.
        jcode_sys::dup2_raw(saved.as_raw_fd(), 1).unwrap();
        outcome.unwrap();
    }

    drop(stdout_writer);
    let mut emitted = String::new();
    std::fs::File::from(stdout_reader)
        .read_to_string(&mut emitted)
        .unwrap();
    let line = emitted
        .lines()
        .find(|l| l.contains("\"sessionUpdate\":\"subagent_update\""))
        .expect("swarm status must forward as subagent_update during waits");
    let value: serde_json::Value = serde_json::from_str(line).unwrap();
    assert_eq!(
        value["params"]["update"]["sessionUpdate"],
        "subagent_update"
    );
    assert_eq!(value["params"]["update"]["sessionId"], "child-1");
}

#[test]
fn session_list_applies_journal_metadata_to_unindexed_snapshots() {
    let _guard = crate::storage::lock_test_env();
    let _home = super::tests::AcpTestHome::new();
    let old_dir = tempfile::tempdir().expect("old dir");
    let old_dir = old_dir
        .path()
        .canonicalize()
        .expect("canonical old dir")
        .to_str()
        .expect("utf-8 old dir")
        .to_string();
    let new_dir = tempfile::tempdir().expect("new dir");
    let new_dir = new_dir
        .path()
        .canonicalize()
        .expect("canonical new dir")
        .to_str()
        .expect("utf-8 new dir")
        .to_string();
    let snapshot = serde_json::json!({
        "id": "session_list_journal",
        "working_dir": old_dir,
        "title": "snapshot title",
        "messages": [],
    });
    let session_path = crate::storage::jcode_dir()
        .expect("home dir")
        .join("sessions")
        .join("session_list_journal.json");
    std::fs::create_dir_all(session_path.parent().expect("sessions dir"))
        .expect("create sessions dir");
    std::fs::write(
        &session_path,
        serde_json::to_vec(&snapshot).expect("snapshot json"),
    )
    .expect("write snapshot");
    // A journal written after the snapshot carries the live metadata: the
    // scan must report the journal's title, dir, and updated_at, not the
    // stale snapshot contents or file mtime.
    let journal_time = "2030-01-01T00:00:00Z";
    let journal = serde_json::json!({
        "meta": {
            "title": "journal title",
            "custom_title": null,
            "working_dir": new_dir,
            "updated_at": journal_time,
            "last_active_at": journal_time,
        },
        "append_messages": [],
    });
    let journal_path = crate::session::session_journal_path_from_snapshot(&session_path);
    std::fs::write(
        &journal_path,
        serde_json::to_vec(&journal).expect("journal json"),
    )
    .expect("write journal");

    let result =
        session_list::session_list_result(&json!({ "cwd": new_dir })).expect("session/list result");
    let sessions = result["sessions"].as_array().expect("sessions");
    assert_eq!(
        sessions.len(),
        1,
        "journal working_dir must drive the filter"
    );
    assert_eq!(sessions[0]["sessionId"], "session_list_journal");
    assert_eq!(sessions[0]["title"], "journal title");
    assert_eq!(
        sessions[0]["updatedAt"].as_str().expect("updatedAt"),
        "2030-01-01T00:00:00+00:00"
    );

    let result =
        session_list::session_list_result(&json!({ "cwd": old_dir })).expect("session/list result");
    assert!(
        result["sessions"].as_array().is_some_and(Vec::is_empty),
        "stale snapshot working_dir must no longer match"
    );
}

// Absolute-path assertions assume Unix-style roots; on Windows `/work/...`
// is not absolute and the helpers rightly reject it.
#[cfg(unix)]
#[test]
fn acp_parameter_validation_keeps_trailing_spaces_in_paths() {
    // Only truly blank values are rejected; meaningful trailing spaces must
    // survive into the PathBuf instead of being trimmed away.
    let with_space = required_cwd_from_params(&json!({"cwd": "/work/tree "}))
        .expect("trailing space path is valid");
    assert_eq!(with_space, std::path::PathBuf::from("/work/tree "));

    let optional =
        optional_absolute_cwd(&json!({"cwd": "/work/dir "})).expect("optional path is valid");
    assert_eq!(optional, Some(std::path::PathBuf::from("/work/dir ")));

    assert!(
        required_cwd_from_params(&json!({"cwd": "   "})).is_err(),
        "blank cwd is still rejected"
    );
    assert_eq!(
        optional_absolute_cwd(&json!({"cwd": "  "})).unwrap(),
        None,
        "blank optional cwd is still treated as absent"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_status_defers_with_history_outside_a_turn() {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let session =
        DaemonSession::new("session".into(), reader, writer, 1).configure_mapper_for_tests(true);
    let (_, mut peer_writer) = peer.into_split();

    let status = ServerEvent::McpStatus {
        servers: vec!["server-a".to_string()],
    };
    let mut json = serde_json::to_string(&turn_envelope(status)).unwrap();
    json.push('\n');
    peer_writer.write_all(json.as_bytes()).await.unwrap();

    // McpStatus maps to an agent_message_chunk for extended-profile clients,
    // so it is conversation-shaped and must defer behind the next prompt
    // instead of escaping an in-flight one.
    let mut deferred_seen = false;
    for _ in 0..50 {
        if let Some(event) = session.try_read_event()
            && session.event_carries_history(&event)
        {
            session
                .deferred_history
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(event);
        }
        if session
            .deferred_history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
            == 1
        {
            deferred_seen = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        deferred_seen,
        "McpStatus must defer as history outside a turn"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn compaction_text_defers_until_next_prompt_for_clients_without_capability() {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    // Extended profile without the compaction capability: map_compaction
    // downgrades the event to an agent_message_chunk, which is conversation
    // text and must not be drained while idle.
    let session = DaemonSession::new("session".into(), reader, writer, 1)
        .reconfigure_mapper_for_tests(AcpProfile::Full, true, false);
    let (_, mut peer_writer) = peer.into_split();

    let compaction = ServerEvent::Compaction {
        trigger: "background".into(),
        pre_tokens: None,
        post_tokens: None,
        tokens_saved: None,
        duration_ms: None,
        messages_dropped: None,
        messages_compacted: None,
        summary_chars: None,
        active_messages: None,
    };
    let mut json = serde_json::to_string(&turn_envelope(compaction)).unwrap();
    json.push('\n');
    peer_writer.write_all(json.as_bytes()).await.unwrap();

    let mut deferred_seen = false;
    for _ in 0..50 {
        if let Some(event) = session.try_read_event()
            && session.event_carries_history(&event)
        {
            session
                .deferred_history
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(event);
        }
        if session
            .deferred_history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
            == 1
        {
            deferred_seen = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        deferred_seen,
        "compaction downgraded to chat text must defer behind the next prompt"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn compaction_updates_forward_for_capability_clients() {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    // With the compaction capability the event maps to session-level
    // compaction_update notifications, which are legal outside a turn.
    let session = DaemonSession::new("session".into(), reader, writer, 1)
        .reconfigure_mapper_for_tests(AcpProfile::Full, true, true);
    let (_, mut peer_writer) = peer.into_split();

    let compaction = ServerEvent::Compaction {
        trigger: "background".into(),
        pre_tokens: None,
        post_tokens: None,
        tokens_saved: None,
        duration_ms: None,
        messages_dropped: None,
        messages_compacted: None,
        summary_chars: None,
        active_messages: None,
    };
    let mut json = serde_json::to_string(&turn_envelope(compaction)).unwrap();
    json.push('\n');
    peer_writer.write_all(json.as_bytes()).await.unwrap();

    let mut forwarded = false;
    for _ in 0..50 {
        if let Some(event) = session.try_read_event() {
            assert!(
                !session.event_carries_history(&event),
                "capability-backed compaction updates are session-level, not history"
            );
            forwarded = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(forwarded, "compaction event must arrive through the pump");
}

#[test]
fn session_list_cwd_filter_skips_indexed_sessions_in_snapshot_scan() {
    let _guard = crate::storage::lock_test_env();
    let _home = super::tests::AcpTestHome::new();
    let match_dir = tempfile::tempdir().expect("cwd filter match dir");
    let working_dir = match_dir
        .path()
        .canonicalize()
        .expect("canonical working dir")
        .to_str()
        .expect("utf-8 working dir")
        .to_string();
    let other_dir = tempfile::tempdir().expect("other project dir");
    let other_dir = other_dir
        .path()
        .canonicalize()
        .expect("canonical other dir")
        .to_str()
        .expect("utf-8 other dir")
        .to_string();
    // Both sessions are persisted and indexed. The other-project snapshot is
    // rewritten as valid JSON whose header claims the matching cwd: if the
    // scan ever rereads it, the lying header surfaces as a phantom session in
    // the results. This keeps the test discriminating: reverting the indexed
    // skip makes the phantom appear and fails the assertions below.
    super::tests::save_session_with_working_dir("session_list_scan_match", None, &working_dir);
    std::thread::sleep(std::time::Duration::from_millis(10));
    super::tests::save_session_with_working_dir("session_list_scan_other", None, &other_dir);
    let snapshot_path = crate::storage::jcode_dir()
        .expect("home dir")
        .join("sessions")
        .join("session_list_scan_other.json");
    let journal_path = crate::session::session_journal_path_from_snapshot(&snapshot_path);
    let lying_snapshot = serde_json::json!({
        "id": "session_list_scan_other",
        "working_dir": working_dir,
        "title": "stale snapshot header claims the other project's cwd",
        "messages": [],
    });
    std::fs::write(
        &snapshot_path,
        serde_json::to_vec(&lying_snapshot).expect("json"),
    )
    .expect("rewrite snapshot with lying header");
    std::fs::write(&journal_path, b"{ not valid json").expect("poison journal");

    let result = session_list::session_list_result(&json!({ "cwd": working_dir }))
        .expect("session/list result");
    let sessions = result["sessions"].as_array().expect("sessions");
    assert_eq!(
        sessions.len(),
        1,
        "only the cwd-matching indexed session must be listed"
    );
    assert_eq!(sessions[0]["sessionId"], "session_list_scan_match");

    // The scan itself is filtered: an unindexed snapshot for the matching
    // dir is still found, and an unindexed snapshot for the other dir is
    // still excluded by the filter.
    let unindexed = serde_json::json!({
        "id": "session_list_scan_unindexed",
        "working_dir": working_dir,
        "title": "unindexed title",
        "messages": [],
    });
    let unindexed_path = crate::storage::jcode_dir()
        .expect("home dir")
        .join("sessions")
        .join("session_list_scan_unindexed.json");
    std::fs::write(
        &unindexed_path,
        serde_json::to_vec(&unindexed).expect("json"),
    )
    .expect("write unindexed snapshot");

    let result = session_list::session_list_result(&json!({ "cwd": working_dir }))
        .expect("session/list result");
    let sessions = result["sessions"].as_array().expect("sessions");
    let mut ids: Vec<&str> = sessions
        .iter()
        .map(|s| s["sessionId"].as_str().expect("sessionId"))
        .collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        vec!["session_list_scan_match", "session_list_scan_unindexed"],
        "unindexed snapshot for the matching dir must be found; the indexed \
         other-project session must never be rescanned, so its lying snapshot \
         header cannot surface a phantom session"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn memory_injected_notices_client_forwards_notice_without_deferring() {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let session =
        DaemonSession::new("session".into(), reader, writer, 1).configure_mapper_for_tests(true);
    let (_, mut peer_writer) = peer.into_split();

    // Another client can run a turn on this session while the ACP client
    // idles; with notices the mapper emits a legal notice, which must not
    // queue behind this client's next prompt.
    let memory = ServerEvent::MemoryInjected {
        count: 2,
        prompt: "p".into(),
        display_prompt: None,
        prompt_chars: 40,
        computed_age_ms: 10,
        entries: None,
    };
    let mut json = serde_json::to_string(&turn_envelope(memory)).unwrap();
    json.push('\n');
    peer_writer.write_all(json.as_bytes()).await.unwrap();

    let mut forwarded = false;
    for _ in 0..50 {
        if let Some(event) = session.try_read_event() {
            assert!(
                !session.event_carries_history(&event),
                "notices-capable memory injections are legal notices, not history"
            );
            forwarded = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        forwarded,
        "memory injection must be forwarded, not deferred"
    );
    assert!(
        session
            .deferred_history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty(),
        "nothing may queue behind the next prompt"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn memory_injected_no_notices_client_defers_as_history() {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = DaemonSession::new("session".into(), reader, writer, 1);
    let (_, mut peer_writer) = peer.into_split();

    // Without notices the same event degrades to an agent message chunk,
    // which is conversation-shaped and must wait for the next prompt.
    let memory = ServerEvent::MemoryInjected {
        count: 2,
        prompt: "p".into(),
        display_prompt: None,
        prompt_chars: 40,
        computed_age_ms: 10,
        entries: None,
    };
    let mut json = serde_json::to_string(&turn_envelope(memory)).unwrap();
    json.push('\n');
    peer_writer.write_all(json.as_bytes()).await.unwrap();

    let mut deferred_seen = false;
    for _ in 0..50 {
        if let Some(event) = session.try_read_event()
            && session.event_carries_history(&event)
        {
            session
                .deferred_history
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(event);
        }
        if !session
            .deferred_history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
        {
            deferred_seen = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        deferred_seen,
        "clients without notices get memory injections as text, so they defer"
    );
}
