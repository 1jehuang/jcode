use super::*;
use jcode_env::EnvVarGuard;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

#[test]
fn staggered_daemons_have_one_sticky_owner_per_home() {
    let home = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut daemons: [PeriodicSync; 20] = std::array::from_fn(|_| PeriodicSync::default());
    for _ in 0..3 {
        for (index, daemon) in daemons.iter_mut().enumerate() {
            assert_eq!(daemon.try_claim(home.path()).unwrap(), index == 0);
        }
    }
    assert!(daemons[1].try_claim(other.path()).unwrap());
    // A home change releases the old lock, even when the new home is busy.
    assert!(!daemons[0].try_claim(other.path()).unwrap());
    assert!(daemons[2].try_claim(home.path()).unwrap());
}

async fn request(listener: &TcpListener, expected: &str) -> TcpStream {
    request_bytes(listener, expected).await.0
}

async fn request_bytes(listener: &TcpListener, expected: &str) -> (TcpStream, Vec<u8>) {
    let (socket, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(socket);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut headers).await.unwrap(), 0);
    }
    assert_eq!(
        headers.lines().next().unwrap(),
        format!("{expected} HTTP/1.1")
    );
    let length = headers
        .to_ascii_lowercase()
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map_or(0, |value| value.parse::<usize>().unwrap());
    assert!(length <= MAX_UPLOAD_BYTES);
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).await.unwrap();
    (reader.into_inner(), bytes)
}

async fn upload_fixture(listener: &TcpListener, id: &str) -> (TcpStream, serde_json::Value) {
    let (socket, bytes) = request_bytes(listener, &format!("POST /mobile/sessions/{id}")).await;
    (socket, serde_json::from_slice(&bytes).unwrap())
}

fn enable_fixture(home: &Path, listener: &TcpListener) -> [EnvVarGuard; 3] {
    let env = [
        EnvVarGuard::set("JCODE_HOME", home),
        EnvVarGuard::set("JCODE_API_KEY", "fixture"),
        EnvVarGuard::set(
            "JCODE_API_BASE",
            format!("http://{}", listener.local_addr().unwrap()),
        ),
    ];
    DIRTY_SESSIONS.lock().unwrap().clear();
    save_state(&MobileSyncState {
        enabled: true,
        ..Default::default()
    })
    .unwrap();
    bind_destination(
        load_state_snapshot(),
        &subscription_api::configured_api_base(),
        "fixture",
    )
    .unwrap();
    env
}

fn fixture(id: &str, count: usize) -> Session {
    fixture_with_origin(id, count, false)
}

fn fixture_with_origin(id: &str, count: usize, phone: bool) -> Session {
    let mut session = Session::create_with_id(id.into(), None, Some(id.into()));
    session.is_debug = false;
    session.created_from_phone = phone;
    for index in 0..count {
        session.add_message(
            Role::User,
            vec![ContentBlock::Text {
                text: format!("synthetic {index}"),
                cache_control: None,
            }],
        );
    }
    session.save().unwrap();
    session
}

async fn checked_upload(
    client: &reqwest::Client,
    listener: &TcpListener,
    id: &str,
    succeed: bool,
) -> serde_json::Value {
    let pass = sync_once(client);
    tokio::pin!(pass);
    let (socket, body) = tokio::select! {
        result = &mut pass => panic!("upload skipped: {result:?}"),
        request = upload_fixture(listener, id) => request,
    };
    respond(
        socket,
        if succeed { "200 OK" } else { "503 Unavailable" },
        "{}",
    )
    .await;
    assert_eq!(
        pass.await.unwrap(),
        SyncReport {
            sessions_uploaded: usize::from(succeed),
            messages_uploaded: if succeed {
                body["messages"].as_array().unwrap().len()
            } else {
                0
            },
            errors: usize::from(!succeed),
        }
    );
    body
}

async fn metadata_upload(
    client: &reqwest::Client,
    listener: &TcpListener,
    id: &str,
    succeed: bool,
) -> serde_json::Value {
    let body = checked_upload(client, listener, id, succeed).await;
    assert_eq!(body["messages"], serde_json::json!([]));
    body
}

async fn no_upload(client: &reqwest::Client, listener: &TcpListener) {
    tokio::select! {
        result = sync_once(client) => assert_eq!(result.unwrap(), SyncReport::default()),
        _ = listener.accept() => panic!("unexpected upload"),
    }
}

#[tokio::test]
async fn user_assistant_and_tool_videos_upload_on_save_not_dormant_reconciliation() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _env = enable_fixture(home.path(), &listener);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let id = "video-roles";
    let mut session = fixture(id, 0);
    let clips = [
        ("video/mp4", "AAAAGGZ0eXBpc29tAAAAAGlzb21tcDQy"),
        ("video/quicktime", "AAAAGGZ0eXBxdCAgAAAAAHF0ICBxdCAg"),
        ("video/webm", "GkXfow=="),
    ];
    let video = |i: usize| ContentBlock::Video {
        media_type: clips[i].0.into(),
        data: clips[i].1.into(),
    };
    session.add_message(Role::User, vec![video(0)]);
    session.save().unwrap();

    // A previous client synced only [Video]. Do not backfill on upgrade.
    let mut old = wire_messages(&session, 0);
    old[0].images.clear();
    let mut state = load_state();
    state.sessions.insert(
        id.into(),
        SessionProgress {
            revision: Some(session_revision(&crate::session::session_path(id).unwrap())),
            wire_version: WIRE_VERSION,
            uploaded: 1,
            fingerprint: Some(wire_fingerprint(&old, 1)),
            ..Default::default()
        },
    );
    save_state(&state).unwrap();
    DIRTY_SESSIONS.lock().unwrap().clear();
    no_upload(&client, &listener).await;

    session.add_message(Role::Assistant, vec![video(1)]);
    session.add_message(
        Role::User,
        vec![
            ContentBlock::ToolResult {
                tool_use_id: "read-video".into(),
                content: "Loaded clip".into(),
                is_error: None,
            },
            video(2),
        ],
    );
    session.save().unwrap();
    let body = checked_upload(&client, &listener, id, true).await;
    let rows = body["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2]["tool_results"][0]["tool_use_id"], "read-video");
    for (i, (mime, data)) in clips.into_iter().enumerate() {
        assert_eq!(rows[i]["seq"], i);
        assert_eq!(rows[i]["role"], ["user", "assistant", "tool"][i]);
        assert!(rows[i]["text"].as_str().unwrap().ends_with("[Video]"));
        assert_eq!(rows[i]["images"][0]["media_type"], mime);
        assert_eq!(rows[i]["images"][0]["data"], data);
    }
    no_upload(&client, &listener).await;
}

const QUOTA: &str = "turn failed (429 Too Many Requests): turn execution or persistence failed: selected serverless account has exhausted its usage quota";

#[tokio::test]
async fn resume_after_legacy_ack_publishes_only_the_missing_failure() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _env = enable_fixture(home.path(), &listener);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let id = "legacy-ack";
    let mut session = fixture(id, 2);
    session.runtime = Some("serverless".into());
    session.model = Some("model".into());
    session.route_api_method = Some("openai-oauth@PRIVATE-LOGIN".into());
    session.messages[1].timestamp = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
    session.record_replay_display_message("error", None, QUOTA);
    session.save().unwrap();
    // The old daemon ACKed the snapshot and journal but never sent errors.
    let path = crate::session::session_path(id).unwrap();
    let before = SessionProgress {
        revision: Some(session_revision(&path)),
        wire_version: WIRE_VERSION,
        uploaded: 2,
        fingerprint: Some(wire_fingerprint(&wire_messages(&session, 0), 2)),
        ..Default::default()
    };
    let mut state = load_state();
    state.sessions.insert(id.into(), before.clone());
    save_state(&state).unwrap();
    DIRTY_SESSIONS.lock().unwrap().clear();
    no_upload(&client, &listener).await;

    // Normal restore persists metadata. No new prompt, consent or wire epoch.
    let mut resumed = Session::load_for_resume(id).unwrap();
    resumed.mark_active_unregistered();
    resumed.save().unwrap();
    let body = checked_upload(&client, &listener, id, true).await;
    let rows = body["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["seq"], 2);
    assert_eq!(rows[0]["role"], "system");
    assert!(
        rows[0]["text"]
            .as_str()
            .unwrap()
            .contains("/model auto-account")
    );
    assert!(!body.to_string().contains("PRIVATE-LOGIN"));
    let after = &load_state().sessions[id];
    assert_eq!(after.uploaded, before.uploaded);
    assert_eq!(after.fingerprint, before.fingerprint);
    assert!(!resumed.allow_account_failover);
    assert_eq!(resumed.messages.len(), 2);
    no_upload(&client, &listener).await;
}

#[tokio::test]
async fn periodic_sync_replaces_legacy_video_notice_once_at_the_acknowledged_slot() {
    use std::hash::{Hash, Hasher};

    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _env = enable_fixture(home.path(), &listener);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let id = "legacy-video-notice";
    let mut session = fixture(id, 1);
    checked_upload(&client, &listener, id, true).await;
    session.record_replay_display_message(
        "error",
        Some("PRIVATE".into()),
        concat!(
            "turn failed (502 Bad Gateway): turn execution or persistence failed: ",
            "hosted turn not replayable: The submitting client could not decode this video. ",
            "Check the file and install FFmpeg 6 or newer on that device."
        ),
    );
    session.save().unwrap();
    let initial = checked_upload(&client, &listener, id, true).await;
    let mut state = load_state();
    let current = state.sessions[id].clone();
    assert_eq!(current.uploaded, 1);
    assert!(current.fingerprint.is_some());
    assert_eq!(current.turn_notice.unwrap().0, current.uploaded);

    // Simulate a released client's ACK without changing the journal or revision.
    let at = session.replay_events[0].timestamp.to_rfc3339();
    let legacy = WireMessage {
        seq: current.uploaded,
        role: "system",
        text: "This turn cannot be replayed.\nCheck the session on the computer.".into(),
        display_text: None,
        tool_calls: vec![],
        tool_results: vec![],
        images: vec![],
        created_at: Some(at.clone()),
    };
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    legacy.hash(&mut hash);
    let ack = Some((legacy.seq, hash.finish()));
    assert_ne!(ack, current.turn_notice);
    state.sessions.get_mut(id).unwrap().turn_notice = ack;
    storage::write_json_secret(&state_path().unwrap(), &state).unwrap();
    assert_eq!(load_state().sessions[id].turn_notice, ack);
    DIRTY_SESSIONS.lock().unwrap().clear();
    *SYNC_MEMORY.lock().unwrap() = None;

    let failed = checked_upload(&client, &listener, id, false).await;
    assert_eq!(load_state().sessions[id].turn_notice, ack);
    no_upload(&client, &listener).await; // preserve normal HTTP backoff
    SYNC_MEMORY
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .failures
        .get_mut(id)
        .unwrap()
        .retry_at = Instant::now();
    let body = checked_upload(&client, &listener, id, true).await;
    assert_eq!(body, failed);
    let rows = body["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["seq"], legacy.seq);
    assert_eq!(rows[0]["role"], "system");
    assert_eq!(rows[0]["created_at"], at);
    assert!(rows[0]["text"].as_str().unwrap().contains("captioned MP4"));
    assert_eq!(body["messages"], initial["messages"]);
    let payload = body.to_string();
    for private in ["PRIVATE", "submitting client", "hosted turn not replayable"] {
        assert!(!payload.contains(private));
    }
    assert_eq!(load_state().sessions[id], current);
    *SYNC_MEMORY.lock().unwrap() = None;
    no_upload(&client, &listener).await;
}

#[tokio::test]
async fn replay_only_failure_reaches_mobile_without_advancing_the_transcript() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _env = enable_fixture(home.path(), &listener);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let id = "failed-turn";
    let upload = async |ok| checked_upload(&client, &listener, id, ok).await;
    let mut session = Session::create_with_id(id.into(), None, Some(id.into()));
    session.is_debug = false;
    // The upload includes cwd. The checkout itself can be named "serverless",
    // which must not mask a leak of that word from the quota diagnostic.
    session.working_dir = Some("fixture-project".into());
    let text = |s: &str| ContentBlock::Text {
        text: s.into(),
        cache_control: None,
    };
    session.add_message(Role::User, vec![text("prompt")]);
    session.messages[0].timestamp = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
    session.save().unwrap();
    assert_eq!(upload(true).await["messages"][0]["text"], "prompt");
    let before = load_state().sessions[id].clone();

    session.record_replay_display_message("error", None, QUOTA);
    session.save().unwrap();
    let path = crate::session::session_path(id).unwrap();
    let revision = session_revision(&path);
    assert_eq!(revision[..2], before.revision.unwrap()[..2]);
    assert!(revision[3] > 0, "failure is only in the journal");
    let failed = upload(false).await;
    assert_eq!(load_state().sessions[id], before);
    no_upload(&client, &listener).await;
    mark_dirty(id);
    let body = upload(true).await;
    assert_eq!(failed["messages"], body["messages"]);
    assert_eq!(
        body["messages"],
        serde_json::json!([{
            "seq": 1, "role": "system", "created_at": session.replay_events[0].timestamp.to_rfc3339(),
            "text": "Account quota exhausted.\nChoose a login with /model on the computer, or wait for quota to reset."
        }])
    );
    assert_eq!(body["cwd"], "fixture-project");
    assert!(!body.to_string().contains("serverless"));
    let after = &load_state().sessions[id];
    assert_eq!(after.revision, Some(revision));
    assert_eq!(after.uploaded, 1);
    assert_eq!(after.fingerprint, before.fingerprint);
    assert_eq!(after.turn_notice.unwrap().0, 1);
    let mut persisted = Session::load_from_path(&path).unwrap();
    assert_eq!(persisted.provider_messages().len(), 1);
    assert_eq!(persisted.rewind_target_count(), 1);
    assert_eq!(wire_messages(&persisted, 0).len(), 1);
    no_upload(&client, &listener).await;

    session.add_message(Role::User, vec![text("retry")]);
    session.save().unwrap();
    let retry = upload(true).await;
    assert_eq!(retry["messages"].as_array().unwrap().len(), 1);
    assert_eq!(retry["messages"][0]["seq"], 1);
    assert_eq!(retry["messages"][0]["text"], "retry");
    assert_eq!(load_state().sessions[id].uploaded, 2);
    assert_eq!(load_state().sessions[id].turn_notice, None);
}

#[tokio::test]
async fn pinned_quota_and_explicit_confirmation_share_one_slot_across_hidden_appends() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _env = enable_fixture(home.path(), &listener);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let id = "pinned-failure";
    let upload = async || checked_upload(&client, &listener, id, true).await;
    let text = |s: &str| ContentBlock::Text {
        text: s.into(),
        cache_control: None,
    };
    let mut session = Session::create_with_id(id.into(), None, Some(id.into()));
    session.is_debug = false;
    session.model = Some("model".into());
    session.runtime = Some("serverless".into());
    session.route_api_method = Some("openai-oauth@PRIVATE-LOGIN".into());
    session.add_message(Role::User, vec![text("prompt")]);
    session.messages[0].timestamp = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
    session.record_replay_display_message("error", None, QUOTA);
    session.add_message(Role::User, vec![text("<system-reminder>PRIVATE-1")]);
    session.save().unwrap();
    let first = upload().await;
    assert!(!first.to_string().contains("PRIVATE"));
    assert_eq!(first["messages"].as_array().unwrap().len(), 2);
    assert_eq!(first["messages"][1]["seq"], 2);
    assert_eq!(
        first["messages"][1]["text"],
        "Account quota exhausted.\nFor a pinned login, send /model auto-account to allow switching among approved accounts for this chat, or choose a login with /model on the computer."
    );

    // No extra wire rows for hidden saves, near misses or arbitrary system text.
    session.add_message(Role::User, vec![text("<system-reminder>PRIVATE-2")]);
    session.record_replay_display_message("system", Some("PRIVATE".into()), AUTO_ACCOUNT_ENABLED);
    session.record_replay_display_message(
        "system",
        None,
        format!("{AUTO_ACCOUNT_ENABLED} PRIVATE"),
    );
    session.save().unwrap();
    metadata_upload(&client, &listener, id, true).await;
    assert_eq!(load_state().sessions[id].turn_notice.unwrap().0, 2);

    session.allow_account_failover = true;
    session.record_replay_display_message("system", None, AUTO_ACCOUNT_ENABLED);
    session.record_replay_display_message("system", None, "PRIVATE");
    session.save().unwrap();
    let confirmed = upload().await;
    assert_eq!(confirmed["messages"].as_array().unwrap().len(), 1);
    assert_eq!(confirmed["messages"][0]["seq"], 2);
    assert_eq!(confirmed["messages"][0]["text"], AUTO_ACCOUNT_ENABLED);
    assert!(!confirmed.to_string().contains("PRIVATE"));
    assert!(
        !serde_json::to_string(&load_state())
            .unwrap()
            .contains("PRIVATE")
    );

    // A fresh process still knows that the gap belongs to a provisional row.
    *SYNC_MEMORY.lock().unwrap() = None;
    session.add_message(Role::Assistant, vec![text("reply")]);
    session.save().unwrap();
    let reply = upload().await;
    assert_eq!(reply["messages"].as_array().unwrap().len(), 2);
    assert_eq!(
        reply["messages"][0],
        serde_json::json!({"seq": 2, "role": "system", "text": ""})
    );
    assert_eq!(reply["messages"][1]["seq"], 3);
    assert_eq!(reply["messages"][1]["text"], "reply");
    let progress = &load_state().sessions[id];
    assert_eq!(progress.uploaded, 4);
    assert_eq!(progress.turn_notice, None);
    assert_eq!(
        progress.fingerprint,
        Some(wire_fingerprint(&wire_messages(&session, 0), 4))
    );

    let _cloud = EnvVarGuard::set("JCODE_CLOUD_MACHINE", "1");
    session.record_replay_display_message("error", None, "PRIVATE");
    session.save().unwrap();
    metadata_upload(&client, &listener, id, true).await;
}

#[tokio::test]
#[cfg(unix)]
async fn periodic_owner_reuses_large_snapshot_across_peer_saves_and_plan_refreshes() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _env = enable_fixture(home.path(), &listener);
    let client = reqwest::Client::new();
    let id = "large-peer";
    let mut session = fixture(id, 1);
    session.add_message(
        Role::User,
        vec![ContentBlock::ToolResult {
            tool_use_id: "large".into(),
            content: "x".repeat(2 * 1024 * 1024),
            is_error: None,
        }],
    );
    session.save().unwrap();
    let path = crate::session::session_path(id).unwrap();
    let plan = home.path().join("todos/large-peer-plan.json");
    let before = journal::SNAPSHOT_LOADS.get();
    for pass in 0..4 {
        if pass == 2 {
            session.model = Some("new model".into());
            session.add_message(
                Role::Assistant,
                vec![ContentBlock::Text {
                    text: "already uploaded by writer".into(),
                    cache_control: None,
                }],
            );
            session.save().unwrap();
        }
        // The writer has its own dirty set and has already committed its ACK.
        DIRTY_SESSIONS.lock().unwrap().clear();
        let count = session.messages.len();
        let ack = SessionProgress {
            wire_version: WIRE_VERSION,
            revision: Some(session_revision(&path)),
            mtime_ms: session_mtime_ms(&path),
            uploaded: count,
            fingerprint: Some(wire_fingerprint(&wire_messages(&session, 0), count)),
            turn_notice: None,
        };
        commit_progress(
            load_state().generation,
            &BTreeMap::from([(id.into(), ack.clone())]),
        )
        .unwrap();
        let title = format!("updated plan {pass}");
        storage::write_json_fast(&plan, &serde_json::json!({"title":title})).unwrap();
        let body = metadata_upload(&client, &listener, id, true).await;
        assert_eq!(body["title"], title);
        if pass >= 2 {
            assert_eq!(body["model"], "new model");
        }
        assert_eq!(load_state().sessions[id], ack);
    }
    session.add_message(
        Role::User,
        vec![ContentBlock::Text {
            text: "not yet uploaded".into(),
            cache_control: None,
        }],
    );
    session.save().unwrap();
    DIRTY_SESSIONS.lock().unwrap().clear();
    let (pass, ()) = tokio::join!(sync_once(&client), async {
        let (socket, body) = upload_fixture(&listener, id).await;
        assert_eq!(body["messages"][0]["seq"], 3);
        assert_eq!(body["messages"][0]["text"], "not yet uploaded");
        respond(socket, "200 OK", "{}").await;
    });
    assert_eq!(pass.unwrap().messages_uploaded, 1);
    assert_eq!(load_state().sessions[id].uploaded, 4);
    assert_eq!(
        journal::SNAPSHOT_LOADS.get() - before,
        1,
        "only the cold pass may load history"
    );
}

#[tokio::test]
async fn sidecar_refresh_after_external_plan_only_change() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _env = enable_fixture(home.path(), &listener);
    let client = reqwest::Client::new();
    let session = fixture("plan-only", MAX_MESSAGES_PER_UPLOAD + 1);
    let path = home.path().join("todos/plan-only-plan.json");
    let plan = serde_json::json!({"title":"New title", "user_intention":"New intent"});
    let (pass, ()) = tokio::join!(sync_once(&client), async {
        let (socket, first) = upload_fixture(&listener, &session.id).await;
        // An external edit during a long upload has no process-local save hint.
        storage::write_json_fast(&path, &plan).unwrap();
        respond(socket, "200 OK", "{}").await;
        let (socket, last) = upload_fixture(&listener, &session.id).await;
        assert_eq!(last["todo_plan"], first["todo_plan"]);
        respond(socket, "200 OK", "{}").await;
    });
    assert_eq!(pass.unwrap().messages_uploaded, session.messages.len());
    let before = load_state();
    let body = metadata_upload(&client, &listener, &session.id, true).await;
    assert_eq!(body["title"], "New title");
    assert_eq!(body["todo_plan"], plan);
    no_upload(&client, &listener).await;
    // A cold daemon must not repost historical plans, but should notice a
    // subsequent deletion. Neither a failed refresh nor its backoff is an ACK.
    File::open(&path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(60))
        .unwrap();
    *SYNC_MEMORY.lock().unwrap() = None;
    no_upload(&client, &listener).await;
    std::fs::remove_file(&path).unwrap();
    metadata_upload(&client, &listener, &session.id, false).await;
    no_upload(&client, &listener).await;
    SYNC_MEMORY
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .failures
        .get_mut(&session.id)
        .unwrap()
        .retry_at = Instant::now();
    let cleared = metadata_upload(&client, &listener, &session.id, true).await;
    assert_eq!(cleared["todo_plan"], serde_json::json!({}));
    assert_eq!(cleared["title"], "plan-only");
    assert_eq!(load_state(), before);
    no_upload(&client, &listener).await;
}

#[tokio::test]
async fn sidecar_refresh_after_legacy_transcript_ack() {
    use crate::todo::TodoItem;
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _env = enable_fixture(home.path(), &listener);
    let client = reqwest::Client::new();
    let id = "large-plan";
    let path = home.path().join("todos/large-plan.json");
    let mut tasks: Vec<_> = (0..5147)
        .map(|i| TodoItem {
            id: i.to_string(),
            content: format!("Task {i}"),
            priority: "high".into(),
            status: "pending".into(),
            ..Default::default()
        })
        .collect();
    for (count, done) in [(1, 5125), (2, 5126)] {
        for task in &mut tasks[..done] {
            task.status = "completed".into();
        }
        storage::write_json_fast(&path, &tasks).unwrap();
        // An older daemon uploads and acknowledges the latest transcript, but
        // omits oversized todo arrays and knows nothing about todo_progress.
        let session = fixture(id, count);
        DIRTY_SESSIONS.lock().unwrap().clear();
        let snapshot = crate::session::session_path(id).unwrap();
        let fingerprint = wire_fingerprint(&wire_messages(&session, 0), count);
        let progress = SessionProgress {
            wire_version: WIRE_VERSION,
            revision: Some(session_revision(&snapshot)),
            mtime_ms: session_mtime_ms(&snapshot),
            uploaded: count,
            // Also exercise an older role rendering with a different digest.
            fingerprint: Some(if count == 1 {
                fingerprint
            } else {
                !fingerprint
            }),
            turn_notice: None,
        };
        commit_progress(
            load_state().generation,
            &BTreeMap::from([(id.into(), progress.clone())]),
        )
        .unwrap();
        let body = metadata_upload(&client, &listener, id, true).await;
        assert_eq!(
            body["todo_progress"],
            serde_json::json!({"done": done,"total":5147})
        );
        assert_eq!(body["todos"][0]["id"], done.to_string());
        assert_eq!(load_state().sessions[id], progress);
        no_upload(&client, &listener).await;
    }
}

fn take_phone_upload_hint() -> bool {
    use futures::FutureExt;
    LOCAL_PHONE_SESSION_UPLOADED
        .notified()
        .now_or_never()
        .is_some()
}

#[tokio::test]
async fn only_first_successful_local_phone_upload_hints_presence() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _env = enable_fixture(home.path(), &listener);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut child = Session::create_with_id("phone-child".into(), None, None);
    child.is_debug = false;
    child.created_from_phone = true;
    for (title, success, expected) in [
        ("failed", false, false),
        ("retry", true, true),
        ("renamed", true, false),
    ] {
        child.custom_title = Some(title.into());
        child.save_prepared().unwrap();
        assert!(
            !take_phone_upload_hint(),
            "save alone must not wake the runner"
        );
        metadata_upload(&client, &listener, &child.id, success).await;
        assert_eq!(take_phone_upload_hint(), expected, "{title}");
    }
    assert_eq!(load_state().sessions[&child.id].uploaded, 0);

    let ordinary = fixture("ordinary", 1);
    let pass = sync_pass(&client, false);
    tokio::pin!(pass);
    let (socket, _) = tokio::select! {
        result = &mut pass => panic!("ordinary upload skipped: {result:?}"),
        request = upload_fixture(&listener, &ordinary.id) => request,
    };
    respond(socket, "200 OK", "{}").await;
    assert_eq!(pass.await.unwrap().sessions_uploaded, 1);
    assert!(!take_phone_upload_hint());

    let _cloud = EnvVarGuard::set("JCODE_CLOUD_MACHINE", "1");
    let mut cloud = Session::create_with_id("cloud".into(), None, None);
    cloud.is_debug = false;
    cloud.created_from_phone = true;
    cloud.save_prepared().unwrap();
    metadata_upload(&client, &listener, &cloud.id, true).await;
    assert!(!take_phone_upload_hint());
}

#[path = "first_phone_upload_tests.rs"]
mod first_phone_upload_tests;

#[tokio::test]
async fn hidden_history_waits_for_first_wire_message_then_syncs_metadata() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _env = enable_fixture(home.path(), &listener);
    let client = reqwest::Client::new();
    let mut session = fixture("hidden-context", 0);
    session.add_message(
        Role::User,
        vec![ContentBlock::Text {
            text: "<system-reminder>context</system-reminder>".into(),
            cache_control: None,
        }],
    );
    timeout(Duration::from_secs(5), async {
        for title in ["initial", "refresh", "legacy"] {
            if title == "legacy" {
                // Older clients acknowledged hidden entries with an empty POST.
                let mut state = load_state();
                let progress = state.sessions.get_mut(&session.id).unwrap();
                progress.uploaded = session.messages.len();
                progress.fingerprint = Some(wire_fingerprint(&[], progress.uploaded));
                save_state(&state).unwrap();
            }
            session.custom_title = Some(title.into());
            session.save().unwrap();
            tokio::select! {
                result = sync_once(&client) => assert_eq!(result.unwrap(), SyncReport::default()),
                _ = listener.accept() => panic!("{title}: attempted to upload hidden history"),
            }
        }

        session.add_message(
            Role::User,
            vec![ContentBlock::ToolResult {
                tool_use_id: "fixture-call".into(),
                content: String::new(),
                is_error: None,
            }],
        );
        session.save().unwrap();
        let (pass, ()) = tokio::join!(sync_pass(&client, false), async {
            let (socket, body) = upload_fixture(&listener, &session.id).await;
            assert_eq!(body["messages"][0]["seq"], 1);
            assert_eq!(body["messages"][0]["role"], "tool");
            respond(socket, "200 OK", "{}").await;
        });
        assert_eq!(pass.unwrap().messages_uploaded, 1);

        session.custom_title = Some("renamed".into());
        session.save().unwrap();
        let (pass, ()) = tokio::join!(sync_pass(&client, false), async {
            let (socket, body) = upload_fixture(&listener, &session.id).await;
            assert_eq!(body["title"], "renamed");
            assert_eq!(body["messages"], serde_json::json!([]));
            respond(socket, "200 OK", "{}").await;
        });
        assert_eq!(pass.unwrap().sessions_uploaded, 1);
        assert_eq!(load_state().sessions[&session.id].uploaded, 2);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn fresh_upload_and_commit_bypass_stalled_request_without_overlapping_same_session() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _env = enable_fixture(home.path(), &listener);
    let client = reqwest::Client::new();
    let mut slow = fixture("slow", 1);
    timeout(Duration::from_secs(5), async {
        let (pass, ()) = tokio::join!(sync_pass(&client, false), async {
            let (held, _) = upload_fixture(&listener, "slow").await;
            slow.add_message(
                Role::Assistant,
                vec![ContentBlock::Text {
                    text: "during".into(),
                    cache_control: None,
                }],
            );
            slow.save().unwrap();
            let started = Instant::now();
            fixture("fresh", 1);
            let (fresh, _) = timeout(Duration::from_secs(1), upload_fixture(&listener, "fresh"))
                .await
                .unwrap();
            eprintln!(
                "held upload to fresh upload: {} ms",
                started.elapsed().as_millis()
            );
            respond(fresh, "200 OK", "{}").await;
            while !load_state().sessions.contains_key("fresh") {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(!load_state().sessions.contains_key("slow"));
            assert!(timeout(SYNC_DEBOUNCE * 2, listener.accept()).await.is_err());
            respond(held, "200 OK", "{}").await;
        });
        assert_eq!(pass.unwrap().sessions_uploaded, 2);
        assert_eq!(load_state().sessions["slow"].uploaded, 1);
        let (pass, ()) = tokio::join!(sync_pass(&client, false), async {
            let (tail, body) = upload_fixture(&listener, "slow").await;
            assert_eq!(body["messages"][0]["seq"], 1);
            respond(tail, "200 OK", "{}").await;
        });
        assert_eq!(pass.unwrap().messages_uploaded, 1);
        assert_eq!(load_state().sessions["slow"].uploaded, 2);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn priority_saves_do_not_cross_account_boundaries() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _env = enable_fixture(home.path(), &listener);
    let client = reqwest::Client::new();
    fixture("previous-account", 1);
    timeout(Duration::from_secs(4), async {
        let (result, ()) = tokio::join!(sync_pass(&client, false), async {
            let (held, _) = upload_fixture(&listener, "previous-account").await;
            let _changed = EnvVarGuard::set("JCODE_API_KEY", "new-fixture-account");
            fixture("new-account", 1);
            assert!(timeout(SYNC_DEBOUNCE * 2, listener.accept()).await.is_err());
            respond(held, "200 OK", "{}").await;
        });
        assert_eq!(result.unwrap().sessions_uploaded, 1);
        assert!(DIRTY_SESSIONS.lock().unwrap().remove("new-account"));
        assert!(!load_state().sessions.contains_key("new-account"));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn retry_skips_only_verified_acknowledged_chunks_and_never_commits_partial_progress() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _env = enable_fixture(home.path(), &listener);
    let client = reqwest::Client::new();
    for (id, rewrite, phone) in [
        ("append", false, false),
        ("rewrite", true, false),
        ("phone-append", false, true),
        ("phone-rewrite", true, true),
    ] {
        let limit = if phone { 500 } else { 200 };
        let mut session = fixture_with_origin(id, limit + 1, phone);
        timeout(Duration::from_secs(5), async {
            let (first, ()) = tokio::join!(sync_pass(&client, false), async {
                let (chunk, body) = upload_fixture(&listener, id).await;
                assert_eq!(body["messages"][0]["seq"], 0);
                respond(chunk, "200 OK", "{}").await;
                let (tail, body) = upload_fixture(&listener, id).await;
                assert_eq!(body["messages"][0]["seq"], limit);
                respond(tail, "503 Unavailable", "{}").await;
            });
            assert_eq!(
                first.unwrap(),
                SyncReport {
                    sessions_uploaded: 0,
                    messages_uploaded: limit,
                    errors: 1
                }
            );
            assert!(!load_state().sessions.contains_key(id));
            assert!(!take_phone_upload_hint());
            if rewrite {
                let mut messages = session.messages.clone();
                messages[0].content = vec![ContentBlock::Text {
                    text: "changed".into(),
                    cache_control: None,
                }]
                .into();
                session.replace_messages(messages);
            }
            session.add_message(
                Role::Assistant,
                vec![ContentBlock::Text {
                    text: "latest".into(),
                    cache_control: None,
                }],
            );
            session.save().unwrap();
            let (retry, ()) = tokio::join!(sync_pass(&client, false), async {
                if rewrite {
                    let (chunk, body) = upload_fixture(&listener, id).await;
                    assert_eq!(body["messages"][0]["seq"], 0);
                    assert_eq!(body["messages"][0]["text"], "changed");
                    respond(chunk, "200 OK", "{}").await;
                }
                let (tail, body) = upload_fixture(&listener, id).await;
                assert_eq!(body["messages"][0]["seq"], limit);
                assert_eq!(body["messages"][1]["text"], "latest");
                respond(tail, "200 OK", "{}").await;
            });
            assert_eq!(
                retry.unwrap().messages_uploaded,
                if rewrite { limit + 2 } else { 2 }
            );
            assert_eq!(take_phone_upload_hint(), phone);
            let progress = load_state().sessions[id].clone();
            assert_eq!(progress.uploaded, limit + 2);
            assert_eq!(
                progress.fingerprint,
                Some(wire_fingerprint(
                    &wire_messages(&session, 0),
                    progress.uploaded
                ))
            );
        })
        .await
        .unwrap();
    }
}

async fn respond(mut socket: TcpStream, status: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(response.as_bytes()).await.unwrap();
}

#[tokio::test]
async fn entitlement_is_owner_only_and_signed_out_daemon_yields() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let _key = EnvVarGuard::set("JCODE_API_KEY", "fixture");
    let _base = EnvVarGuard::set(
        "JCODE_API_BASE",
        format!("http://{}", listener.local_addr().unwrap()),
    );
    let client = reqwest::Client::new();
    let mut owner = PeriodicSync::default();
    let mut peer = PeriodicSync::default();
    timeout(Duration::from_secs(3), async {
        let (result, ()) = tokio::join!(owner.tick(&client), async {
            let check = request(&listener, "GET /me").await;
            respond(check, "503 Unavailable", "{}").await;
        });
        result.unwrap();
        assert!(!is_enabled());
        // Neither another daemon nor the next 20s tick should repeat /me.
        peer.tick(&client).await.unwrap();
        owner.tick(&client).await.unwrap();
        let _signed_out = EnvVarGuard::remove("JCODE_API_KEY");
        owner.tick(&client).await.unwrap();
        assert!(peer.try_claim(home.path()).unwrap());
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "child fixture for periodic_owner_fails_over_across_processes"]
async fn periodic_owner_child() {
    if jcode_env::var("JCODE_MOBILE_SYNC_CHILD").as_deref() != Ok("1") {
        return;
    }
    let client = reqwest::Client::new();
    let mut owner = PeriodicSync::default();
    let first = owner.tick(&client).await.unwrap();
    assert_eq!(first.errors, 1);
    assert_eq!(
        first.sessions_uploaded, 0,
        "peer already uploaded the next candidate"
    );
    assert_eq!(
        owner.tick(&client).await.unwrap(),
        SyncReport::default(),
        "retry must back off"
    );
    println!("owner-idle");
    // The parent closes this pipe to let the child exit normally.
    std::io::stdin().read_line(&mut String::new()).unwrap();
}

#[tokio::test]
async fn periodic_owner_fails_over_across_processes() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let _key = EnvVarGuard::set("JCODE_API_KEY", "fixture");
    let _base = EnvVarGuard::set("JCODE_API_BASE", &base);
    DIRTY_SESSIONS.lock().unwrap().clear();
    save_state(&MobileSyncState {
        enabled: true,
        ..Default::default()
    })
    .unwrap();
    let sessions = home.path().join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    for id in ["fresh", "slow"] {
        let mut session = Session::create_with_id(id.into(), None, None);
        session.is_debug = false;
        session.add_message(
            Role::User,
            vec![ContentBlock::Text {
                text: id.into(),
                cache_control: None,
            }],
        );
        storage::write_json_fast(&sessions.join(format!("{id}.json")), &session).unwrap();
    }
    // Reconciliation is newest first. Hold the first request while another
    // process saves and uploads the second candidate in the same inventory.
    File::open(sessions.join("fresh.json"))
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(60))
        .unwrap();
    let mut child = jcode_env::tokio_command(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "mobile_sync::background::tests::periodic_owner_child",
            "--ignored",
            "--nocapture",
        ])
        .env_clear()
        .env("JCODE_MOBILE_SYNC_CHILD", "1")
        .env("JCODE_HOME", home.path())
        .env("TMPDIR", home.path())
        .env("JCODE_TEST_SESSION", "1")
        .env("JCODE_API_KEY", "fixture")
        .env("JCODE_API_BASE", base)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    timeout(Duration::from_secs(10), async {
        let slow = request(&listener, "POST /mobile/sessions/slow").await;
        let background = tokio::spawn(background_sync());
        notify_session_persisted("fresh");
        let fresh = timeout(
            Duration::from_secs(1),
            request(&listener, "POST /mobile/sessions/fresh"),
        )
        .await
        .unwrap();
        respond(fresh, "200 OK", "{}").await;
        while !load_state().sessions.contains_key("fresh") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        background.abort();
        assert!(background.await.unwrap_err().is_cancelled());
        respond(slow, "503 Unavailable", "{}").await;
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        while !lines
            .next_line()
            .await
            .unwrap()
            .unwrap()
            .contains("owner-idle")
        {}
        assert!(!load_state().sessions.contains_key("slow"));
        let mut peer = PeriodicSync::default();
        let client = reqwest::Client::new();
        assert_eq!(peer.tick(&client).await.unwrap(), SyncReport::default());
        assert!(child.wait().await.unwrap().success()); // Closes child stdin.
        let (result, ()) = tokio::join!(peer.tick(&client), async {
            let retry = request(&listener, "POST /mobile/sessions/slow").await;
            respond(retry, "200 OK", "{}").await;
        });
        assert_eq!(result.unwrap().messages_uploaded, 1);
        assert_eq!(load_state().sessions.len(), 2);
    })
    .await
    .unwrap();
}
