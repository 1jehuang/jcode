use super::*;
use jcode_serverless::gateway::SessionErrorSnapshot;

const WORKER: &str = "sess_36d9194d-afa5-418a-be7d-37527c27aa59";

#[test]
fn clipped_extraction_previews_are_not_replayed_as_user_commands() {
    let prefix = "**User:** <system-reminder> # Session Context Date: 2026-12-19 Time: 00:59…";
    assert!(is_auxiliary_preview(WORKER, prefix));
    assert!(is_auxiliary_preview(
        WORKER,
        &prefix.replace("Date:", "Self-development mode: desktop Date:")
    ));
    assert!(!is_auxiliary_preview("session_real", prefix));
    assert!(!is_auxiliary_preview("sess_not-an-id", prefix));
    assert!(!is_auxiliary_preview(WORKER, "**User:** ordinary markdown"));
    let source = ReplaySource::new("t".into(), WORKER.into());
    let mut snap = snapshot();
    snap.session_usage[0].session_id = WORKER.into();
    snap.session_usage[0].last_prompt = Some(prefix.into());
    for item in &mut snap.onboarding[0].events {
        item.session_id = Some(WORKER.into());
        if item.kind == "submitted" {
            item.detail = format!("openai · {prefix}");
        }
    }
    let file = source
        .to_session(&json!({}), "test", &source.info(Some(&snap)))
        .unwrap();
    assert_eq!(file["messages"], json!([]));
    assert_eq!(file["replay_events"].as_array().unwrap().len(), 2);
    assert!(!file.to_string().contains("Session Context"));
}

fn turn(at: u64, status: &str, reason: &str) -> TurnLogEntry {
    TurnLogEntry {
        at_unix_s: at,
        provider: "openai".into(),
        status: status.into(),
        error: (!reason.is_empty())
            .then(|| format!("turn execution or persistence failed: {reason}")),
        ..Default::default()
    }
}

fn user(command: &str) -> Value {
    json!({"role":"user", "content":[{"type":"text", "text":command}]})
}

fn answer(text: &str) -> Value {
    json!({"role":"assistant", "content":[{"type":"text", "text":text}]})
}

#[test]
fn compacted_replay_joins_the_relay_prefix_to_native_tools_and_times_errors_by_turn() {
    let mut snap = snapshot();
    snap.onboarding.clear();
    snap.session_usage.clear();
    let summary = user(
        "## Previous Conversation Summary\n\n**[Emergency compaction]**: 3825 messages were dropped to recover from context overflow.\n\n---\n\n",
    );
    let wake = user("<system-reminder>\nReview elapsed runtime.\n</system-reminder>");
    let call =
        json!({"role":"assistant","content":[{"type":"tool_use","id":"c","name":"bg","input":{}}]});
    let result = json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"c","content":"done"}]});
    let mut echoed = answer("running");
    echoed["timestamp"] = json!("2026-12-17T00:32:08Z");
    let saved = json!({
        "turns":[{"prompt":"start", "response":"started"},
            {"prompt":wake["content"][0]["text"], "response":"running"},
            {"prompt":"continue", "response":"finished"}],
        "relay_history":[user("start"),
            {"role":"assistant", "content":[{"type":"tool_use","id":"earlier","name":"read","input":{}}]},
            {"role":"user", "content":[{"type":"tool_result","tool_use_id":"earlier","content":"sk-proj-abcdefgh12345678"}]},
            answer("started"),wake,echoed,user("continue"),answer("finished")],
        "context":{"history":[summary,wake,answer("running"),user("continue"),call,result,answer("finished")]}
    });
    let out = replay(
        saved,
        vec![
            turn(1, "200 OK", ""),
            turn(2, "409 Conflict", "before wake"),
            turn(3, "200 OK", ""),
            turn(4, "429 Too Many Requests", "before continue"),
            turn(5, "200 OK", ""),
        ],
        &snap,
    );
    let messages = out["messages"].as_array().unwrap();
    assert_eq!(out["replay_facts"]["snapshot"], true);
    assert_eq!(
        messages.iter().filter_map(input).collect::<Vec<_>>(),
        ["start", "continue"]
    );
    assert_eq!(messages.len(), 9);
    assert_eq!(messages[1]["content"][0]["id"], "earlier");
    assert_eq!(messages[2]["content"][0]["content"], "sk-proj-[redacted]");
    assert_eq!(messages[6]["content"][0]["id"], "c");
    assert_eq!(messages[7]["content"][0]["tool_use_id"], "c");
    assert_eq!(messages[8]["content"][0]["text"], "finished");
    let events = out["replay_events"].as_array().unwrap();
    assert_eq!(events.len(), 4);
    assert_eq!(events[0]["role"], "system");
    assert!(events[0]["content"].as_str().unwrap().contains("3825"));
    assert_eq!(events[1]["role"], "error");
    assert_eq!(events[2]["content"], "Review elapsed runtime.");
    assert_eq!(events[3]["role"], "error");
    assert!(stamp(&events[1]) < stamp(&messages[4]));
    assert!(stamp(&events[3]) < stamp(&messages[5]));
    assert!(!out.to_string().contains("## Previous Conversation Summary"));
}

#[test]
fn malformed_compaction_count_uses_a_generic_notice() {
    let summary = user(
        "## Previous Conversation Summary\n\n**[Emergency compaction]**: unknown messages dropped\n\n---\n\n",
    );
    let saved = json!({"context":{"history":[summary, user("continue"), answer("done")]}});
    let out = ReplaySource::new("t".into(), "s".into())
        .to_session(&saved, "test", &SessionInfo::default())
        .unwrap();
    assert_eq!(out["replay_events"][0]["content"], "Context compacted");
    assert!(!out.to_string().contains("unknown messages"));
}

#[test]
fn cut_inside_turn_recovers_its_input_but_not_an_unrelated_relay() {
    let saved = json!({
        "turns":[{"prompt":"plan", "response":"ready"}, {"prompt":"run", "response":"done"}],
        "context":{"history":[
            user("## Previous Conversation Summary\n\nnormal checkpoint\n\n---\n\n"),
            {"role":"assistant","content":[{"type":"tool_use","id":"retained","name":"read","input":{}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"retained","content":"ok"}]},
            answer("done")
        ]},
        "relay_history":[user("not shared"),answer("done")]
    });
    let out = ReplaySource::new("t".into(), "s".into())
        .to_session(&saved, "test", &SessionInfo::default())
        .unwrap();
    let messages = out["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 6);
    assert_eq!(
        messages.iter().filter_map(input).collect::<Vec<_>>(),
        ["plan", "run"]
    );
    assert_eq!(messages[3]["content"][0]["id"], "retained");
    assert_eq!(out["replay_events"][0]["content"], "Context compacted");
    assert!(!out.to_string().contains("not shared"));
}

#[test]
fn compacted_live_checkpoint_backfills_only_missing_turns_and_keeps_repeats() {
    let summary = json!({"role":"user", "content":[{"type":"open_a_i_compaction","encrypted_content":"opaque"}]});
    let saved = json!({
        "turns":[{"prompt":"sk-proj-abcdefgh12345678", "response":"done"},
            {"prompt":"again", "response":"done"},{"prompt":"again", "response":"done"}],
        "relay_history":[summary,user("again"),answer("done"),user("pending")],
        "live_progress":{"seq":2}
    });
    let out = ReplaySource::new("t".into(), "s".into())
        .to_session(&saved, "test", &SessionInfo::default())
        .unwrap();
    let messages = out["messages"].as_array().unwrap();
    assert_eq!(
        messages.iter().filter_map(input).collect::<Vec<_>>(),
        ["sk-proj-[redacted]", "again", "again", "pending"]
    );
    assert_eq!(messages.len(), 7);
    assert_eq!(out["replay_facts"]["live_progress"]["seq"], 2);
    assert_eq!(out["replay_events"][0]["role"], "system");
    assert!(!out.to_string().contains("opaque"));
}

#[test]
fn genuine_summary_heading_and_mixed_reminder_are_not_synthetic() {
    let mut typed = user("## Previous Conversation Summary\n\nmy own notes\n\n---\n\n");
    typed["timestamp"] = json!("2026-12-17T01:00:00Z");
    let saved = json!({"context":{"history":[typed,answer("ok"),
        user("<system-reminder>\nnotice\n</system-reminder>\nmy question")]},
        "relay_history":[user("unrelated"),answer("other")]});
    let out = ReplaySource::new("t".into(), "s".into())
        .to_session(&saved, "test", &SessionInfo::default())
        .unwrap();
    assert_eq!(out["messages"].as_array().unwrap().len(), 3);
    assert!(out.to_string().contains("my own notes"));
    assert!(out.to_string().contains("my question"));
    assert!(!out.to_string().contains("unrelated"));
}

fn event(at: u64, kind: &str, detail: &str) -> OnboardingEvent {
    OnboardingEvent {
        at_unix_s: at,
        kind: kind.into(),
        session_id: Some("s".into()),
        detail: detail.into(),
    }
}

fn snapshot() -> GatewayStatusSnapshot {
    let mut snap = crate::demo_snapshot();
    snap.onboarding[0].tenant_id = "t".into();
    snap.onboarding[0].events = vec![
        event(10, "submitted", "openai · cd example"),
        event(11, "failed", "429 Too Many Requests: quota preview…"),
        event(12, "submitted", "openai · cd example"),
        event(12, "failed", "409 Conflict: cooling down"),
    ];
    snap.session_usage = vec![SessionUsageSnapshot {
        tenant_id: "t".into(),
        session_id: "s".into(),
        prompt_count: Some(2),
        last_prompt: Some("cd example".into()),
        last_error: Some(SessionErrorSnapshot {
            at_unix_s: 12,
            message: "409: cooling down".into(),
        }),
        ..Default::default()
    }];
    snap
}

fn replay(saved: Value, turns: Vec<TurnLogEntry>, snap: &GatewayStatusSnapshot) -> Value {
    let mut source = ReplaySource::new("t".into(), "s".into());
    source.turns = turns;
    source
        .to_session(&saved, "test", &source.info(Some(snap)))
        .unwrap()
}

#[test]
fn retry_commands_keep_their_own_errors_despite_clock_skew_and_identical_text() {
    let mut cmd = user("cd example");
    cmd["timestamp"] = json!("2026-12-17T07:01:42Z");
    for history in [vec![], vec![cmd.clone()], vec![cmd.clone(), cmd.clone()]] {
        let file = replay(
            json!({"relay_history": history}),
            vec![
                turn(11, "429 Too Many Requests", "Quota reached. Resets in 37m."),
                turn(12, "409 Conflict", "cooling down"),
            ],
            &snapshot(),
        );
        let messages = file["messages"].as_array().unwrap();
        let errors = file["replay_events"].as_array().unwrap();
        assert_eq!((messages.len(), errors.len()), (2, 2));
        for i in 0..2 {
            assert_eq!(input(&messages[i]).as_deref(), Some("cd example"));
            assert_eq!(errors[i]["event"], "display_message");
            assert_eq!(errors[i]["role"], "error");
            assert!(stamp(&messages[i]).unwrap() < stamp(&errors[i]).unwrap());
        }
        assert!(stamp(&errors[0]).unwrap() < stamp(&messages[1]).unwrap());
        assert!(
            errors[0]["content"]
                .as_str()
                .unwrap()
                .contains("Resets in 37m")
        );
        assert!(
            errors[1]["content"]
                .as_str()
                .unwrap()
                .contains("409 Conflict")
        );
        assert!(!file.to_string().contains("quota preview"));
    }
}

#[test]
fn failed_setup_replay_shows_requested_models_but_not_pasted_tokens() {
    let key = "hf_0123456789abcdefghijklmnop";
    let mut snap = snapshot();
    for i in [0, 2] {
        snap.onboarding[0].events[i].detail = format!("openai · {key}");
    }
    let mut quota = turn(11, "429 Too Many Requests", "Resets in 3h.");
    quota.requested_model = Some("gpt-5.6-luna".into());
    let mut cooldown = turn(12, "409 Conflict", "cooling down");
    cooldown.requested_model = Some("gpt-5.6-terra".into());
    let file = replay(
        json!({"relay_history":[user(key)]}),
        vec![quota, cooldown],
        &snap,
    );
    let text = file.to_string();
    assert!(!text.contains(key));
    assert_eq!(text.matches("hf_[redacted]").count(), 2);
    for (i, model) in ["gpt-5.6-luna", "gpt-5.6-terra"].iter().enumerate() {
        let detail = file["replay_events"][i]["content"].as_str().unwrap();
        assert!(detail.contains("requested") && detail.contains(model));
    }
}

#[test]
fn missing_transcript_replays_only_scoped_evidence_and_masks_pasted_keys() {
    let mut snap = snapshot();
    let mut unrelated = snap.onboarding[0].clone();
    unrelated.tenant_id = "other".into();
    unrelated.events = vec![event(1, "failed", "private tenant error")];
    snap.onboarding.insert(0, unrelated);
    snap.onboarding[1].events[0].detail =
        "openai · jcode auth test sk-proj-abcdef0123456789".into();
    snap.onboarding[1].events[1].detail = "429 quota jck_live_1234567890abcdef".into();
    let mut other_session = event(9, "failed", "private sibling error");
    other_session.session_id = Some("s2".into());
    snap.onboarding[1].events.push(other_session);
    let file = replay(json!({}), vec![], &snap);
    assert_eq!(file["replay_events"].as_array().unwrap().len(), 2);
    assert_eq!(file["messages"].as_array().unwrap().len(), 2);
    let text = file.to_string();
    assert!(text.contains("jcode auth test sk-proj-[redacted]"));
    assert!(text.contains("jck_live_[redacted]"));
    assert!(!text.contains("private") && !text.contains("abcdef"));
    let source = ReplaySource::new("missing".into(), "s".into());
    assert!(
        source
            .to_session(&json!({}), "title", &source.info(Some(&snap)))
            .is_err()
    );
}

#[test]
fn full_checkpoint_beats_preview_and_a_live_retry_never_gets_the_old_error() {
    let mut snap = snapshot();
    snap.onboarding[0].events.truncate(2);
    snap.onboarding[0].events[0].detail = "openai · cd example…".into();
    snap.session_usage.clear();
    let file = replay(
        json!({"relay_history":[user("cd example\nmore"),user("new live input")],
        "live_progress":{"seq":1}}),
        vec![],
        &snap,
    );
    let messages = file["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(input(&messages[0]).unwrap(), "cd example\nmore");
    assert!(stamp(&file["replay_events"][0]) < stamp(&messages[1]));
    assert_eq!(file["replay_facts"]["live_progress"]["seq"], 1);
}

#[test]
fn mixed_session_preserves_tool_rounds_and_keeps_failure_before_successful_retry() {
    let mut snap = snapshot();
    snap.onboarding.clear();
    snap.session_usage[0].last_prompt = Some("succeeded".into());
    let file = replay(
        json!({"context":{"history":[
            user("run"),
            {"role":"assistant","content":[{"type":"tool_use","id":"a","name":"bash","input":{"command":"ls"}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"a","content":"ok"}]},
            {"role":"assistant","content":[{"type":"text","text":"success"}]},
            user("failed"), user("succeeded"),
            {"role":"assistant","content":[{"type":"text","text":"done"}]}
        ]}}),
        vec![
            turn(8, "200 OK", ""),
            turn(12, "409 Conflict", "cooling down"),
            turn(20, "200 OK", ""),
        ],
        &snap,
    );
    let messages = file["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 7);
    assert_eq!(messages[1]["content"][0]["input"]["command"], "ls");
    assert_eq!(file["replay_events"].as_array().unwrap().len(), 1);
    assert!(stamp(&file["replay_events"][0]) < stamp(&messages[5]));
    assert_eq!(input(&messages[4]).as_deref(), Some("failed"));
}

#[test]
fn after_success_latest_failure_recovers_the_latest_input_not_in_the_saved_transcript() {
    let mut snap = snapshot();
    snap.onboarding.clear();
    let file = replay(
        json!({"turns":[{"prompt":"old","response":"ok"}]}),
        vec![
            turn(8, "200 OK", ""),
            turn(12, "409 Conflict", "cooling down"),
        ],
        &snap,
    );
    assert_eq!(file["messages"].as_array().unwrap().len(), 3);
    assert_eq!(input(&file["messages"][2]).as_deref(), Some("cd example"));
    assert_eq!(file["replay_events"].as_array().unwrap().len(), 1);
}

#[test]
fn status_only_or_error_only_still_opens_and_never_invents_a_reply() {
    let mut snap = snapshot();
    snap.onboarding.clear();
    let file = replay(json!({}), vec![], &snap);
    assert_eq!(file["messages"].as_array().unwrap().len(), 1);
    assert!(
        file["replay_events"][0]["content"]
            .as_str()
            .unwrap()
            .contains("409: cooling down")
    );
    snap.session_usage.clear();
    let file = replay(
        json!({}),
        vec![turn(5, "502 Bad Gateway", "offline")],
        &snap,
    );
    assert!(file["messages"].as_array().unwrap().is_empty());
    assert_eq!(file["replay_events"][0]["role"], "error");
}

#[test]
fn injected_context_is_not_the_first_numbered_command() {
    let context = user("<system-reminder>\n# Session Context\nOS: windows\n</system-reminder>");
    let file = replay(
        json!({"relay_history":[context, user("cd example"), user("cd example")]}),
        vec![],
        &snapshot(),
    );
    assert_eq!(file["messages"].as_array().unwrap().len(), 2);
    assert_eq!(file["replay_events"][0]["role"], "system");
    assert_eq!(file["created_at"], file["replay_events"][0]["timestamp"]);
    assert_eq!(file["updated_at"], file["replay_events"][2]["timestamp"]);
    assert!(stamp(&file["replay_events"][0]) < stamp(&file["messages"][0]));
    assert_eq!(file["replay_events"][1]["role"], "error");
}
