use super::*;

const QUOTA: &str = "turn failed (429 Too Many Requests): turn execution or persistence failed: selected serverless account has exhausted its usage quota";
const COMMITTED: &str = "turn failed (409 Conflict): turn execution or persistence failed: hosted turn not replayable: selected serverless account has exhausted its usage quota";

fn restore(rows: &[(&str, &str)]) -> App {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.is_remote = true;
    app.remote_session_id = Some("quota-history".into());
    app.input = "unsent draft".into();
    let messages = rows
        .iter()
        .map(|&(role, content)| crate::protocol::HistoryMessage {
            role: role.into(),
            content: content.into(),
            tool_calls: None,
            tool_data: None,
            response_stats: None,
        })
        .collect();
    let before = remote.next_request_id_for_test();
    assert!(app.handle_server_event(
        delta_history_event("quota-history", messages, None),
        &mut remote
    ));
    rt.block_on(remote::process_remote_followups(&mut app, &mut remote));
    assert_eq!(remote.next_request_id_for_test(), before);
    assert!(app.rate_limit_pending_message.is_none() && app.rate_limit_reset.is_none());
    assert!(app.pending_provider_failover.is_none() && app.pending_fallback_resend.is_none());
    assert!(app.pending_fallback_offer.is_none() && app.queued_messages().is_empty());
    assert_eq!(app.input, "unsent draft");
    assert_eq!(app.display_messages().len(), rows.len());
    app
}

#[test]
fn hosted_video_failure_explains_no_resend_once_live_and_restored() {
    let video = concat!(
        "turn failed (502 Bad Gateway): turn execution or persistence failed: ",
        "hosted turn not replayable: The submitting client could not decode this video. ",
        "Check the file and install FFmpeg 6 or newer on that device."
    );
    let mut live = create_test_app();
    live.input = "unsent draft".into();
    let before = live.display_messages().len();
    live.handle_turn_error(video);
    assert_eq!(live.input, "unsent draft");
    assert_eq!(live.display_messages().len(), before + 1);
    let notice = &live.display_messages()[before].content;
    assert!(notice.contains("video") && notice.contains("MP4"));
    assert!(notice.contains("did not resend") && !notice.contains("502"));

    let padded = format!("{video}\n");
    let quoted = format!("tool failed: {video}");
    let unfamiliar = video.replace("decode this video", "read device E731");
    let rows = [
        ("error", video),
        ("assistant", video),
        ("error", padded.as_str()),
        ("error", quoted.as_str()),
        ("error", unfamiliar.as_str()),
    ];
    let saved = restore(&rows);
    assert_eq!(&saved.display_messages()[0].content, notice);
    for (message, (_, content)) in saved.display_messages().iter().zip(rows).skip(1) {
        assert_eq!(message.content, content);
    }
}

#[test]
fn restored_hosted_quota_errors_explain_next_steps_without_replay() {
    for cause in [QUOTA, COMMITTED] {
        let app = restore(&[("user", "original prompt"), ("error", cause)]);
        let notice = &app.display_messages()[1];
        assert_eq!(notice.role, "error");
        assert!(!notice.content.contains("turn failed"));
        assert!(notice.content.contains("quota"));
        if cause == QUOTA {
            assert!(notice.content.contains("login with /model"));
            assert!(notice.content.contains("/account"));
            assert!(notice.content.contains("If this chat is pinned"));
            assert!(notice.content.contains("/model auto-account"));
        } else {
            assert!(notice.content.contains("Check completed tools"));
            assert!(notice.content.contains("did not resend"));
            assert!(!notice.content.contains("auto-account"));
        }
    }
}

#[test]
fn restored_hosted_quota_errors_require_exact_error_rows() {
    let unknown = COMMITTED.replace("not replayable", "outcome unknown");
    let other = COMMITTED.replace("usage quota", "rate limit");
    let extra = format!("{QUOTA} (retry_after_secs=60)");
    let padded = format!("{QUOTA}\n");
    let rows = [
        ("user", QUOTA),
        ("assistant", COMMITTED),
        ("system", QUOTA),
        (
            "error",
            "selected serverless account has exhausted its usage quota",
        ),
        ("error", "turn failed (429 Too Many Requests): rate limited"),
        (
            "error",
            "turn failed (409 Conflict): session already has an active turn",
        ),
        ("error", unknown.as_str()),
        ("error", other.as_str()),
        ("error", extra.as_str()),
        ("error", padded.as_str()),
        ("user", COMMITTED),
    ];
    let app = restore(&rows);
    for (message, (role, content)) in app.display_messages().iter().zip(rows) {
        assert_eq!(message.role, role);
        assert_eq!(message.content, content);
    }
}
