//! Client-reported evidence is distinct from provider history. Never infer a
//! displayed header or a local command from a prompt or an onboarding preview.
use super::*;
use jcode_serverless::gateway::client_view::{Action, ClientView, MAX_ACTIONS};

/// Leave the display explicitly unknown on legacy or incompatible snapshots.
/// Do not pass arbitrary JSON (especially command arguments) to the viewer.
pub(super) fn reported(saved: &Value) -> Option<ClientView> {
    let raw = saved.get("client_view")?;
    if raw["actions"].as_array()?.len() > MAX_ACTIONS {
        return None;
    }
    let Ok(view) = serde_json::from_value::<ClientView>(raw.clone()) else {
        return None;
    };
    (view.frame.cols != 0 && view.frame.rows != 0).then_some(view)
}

/// `jcode replay` exits on an empty timeline. `export_timeline` also skips
/// user inputs without text or tool results, e.g. a pending image alone.
/// Use a display-only notice, never an invented user or assistant turn.
pub(super) fn idle_notice(messages: &[Value]) -> Option<&'static str> {
    if messages.is_empty() {
        return Some("No chat messages recorded");
    }
    let visible = messages.iter().any(|message| {
        message["role"] == "assistant"
            || message["content"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|b| {
                    b["type"] == "tool_result"
                        || (b["type"] == "text"
                            && b["text"].as_str().is_some_and(|t| !t.is_empty()))
                })
    });
    (!visible).then_some("No replayable chat text")
}

/// Use display rows, not chat inputs or shell events. The timestamp in the
/// label is the client's clock, never a synthetic replay pacing timestamp.
pub(super) fn append_actions(events: &mut Vec<Value>, view: &ClientView, fallback: DateTime<Utc>) {
    let at = |seconds| attempts::instant(seconds).filter(|_| seconds != 0);
    if view.truncated {
        let first = view.actions.iter().filter_map(|e| at(e.at_unix_s)).min();
        events.push(json!({"event":"display_message", "role":"system",
            "timestamp":first.unwrap_or(fallback), "content":"Client action history incomplete"}));
    }
    for event in &view.actions {
        let time = at(event.at_unix_s);
        let clock = time.map_or_else(
            || "time unknown".to_owned(),
            |t| t.format("%H:%M:%S UTC").to_string(),
        );
        let kind = match event.action {
            Action::Setup(_) | Action::ModelSelected => "choice",
            Action::Command(_) | Action::Shell => "command",
        };
        let content = format!("Client {kind} · {} · {clock}", event.action.label());
        events.push(json!({"event":"display_message", "role":"system",
            "timestamp":time.unwrap_or(fallback), "content":content}));
    }
    // Preserve capture order (including repeats) within a single clock tick.
    if !view.actions.is_empty() || view.truncated {
        events.sort_by_cached_key(attempts::stamp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> Value {
        json!({
            "updated_at_unix_s": 30, "header_seen": true, "truncated": false,
            "frame":{"cols":98,"rows":27,"centered":true,"header":"scrolled_off","surface":"model_picker"},
            "actions":[]
        })
    }

    fn replay(saved: &Value) -> Value {
        ReplaySource::new("t".into(), "s".into())
            .to_session(saved, "test", &SessionInfo::default())
            .unwrap()
    }

    #[test]
    fn client_only_session_opens_before_any_chat_and_preserves_current_vs_ever_seen() {
        let view = report();
        let file = replay(&json!({"turns":[],"client_view":view}));
        assert_eq!(file["replay_facts"]["client_view"], view);
        assert_eq!(file["replay_facts"]["background"], false);
        assert!(file["replay_facts"]["live_progress"].is_null());
        assert_eq!(file["messages"], json!([]));
        assert_eq!(file["replay_events"][0]["role"], "system");
        assert_eq!(
            file["replay_events"][0]["content"],
            "No chat messages recorded"
        );
        assert_eq!(file["created_at"], "1970-01-01T00:00:30Z");
    }

    #[test]
    fn untimed_chat_does_not_begin_after_the_last_observation() {
        let saved = json!({"client_view": report(), "turns":[{"prompt":"hello", "response":"hi"}]});
        let file = replay(&saved);
        assert_eq!(file["created_at"], "1970-01-01T00:00:30Z");
        assert_eq!(file["updated_at"], file["created_at"]);
        assert_eq!(file["replay_events"], json!([]));
        assert!(file["messages"][0].get("timestamp").is_none());
    }

    #[test]
    fn stale_discovery_never_claims_display_facts_or_an_active_connection() {
        let mut snap = crate::demo_snapshot();
        snap.onboarding[0].events.push(OnboardingEvent {
            kind: "client_view".into(),
            at_unix_s: 30,
            session_id: Some("old".into()),
            detail: "Client display connected".into(),
        });
        let source = ReplaySource::new("jeremy".into(), "old".into());
        let info = source.info(Some(&snap));
        assert!(!info.attached);
        let file = source.to_session(&json!({}), "test", &info).unwrap();
        assert!(file["replay_facts"]["client_view"].is_null());
        assert_eq!(file["messages"], json!([]));
        assert_eq!(
            file["replay_events"][0]["content"],
            "No chat messages recorded"
        );
        let other = ReplaySource::new("other".into(), "old".into());
        assert!(
            other
                .to_session(&json!({}), "test", &other.info(Some(&snap)))
                .is_err()
        );
    }

    #[test]
    fn first_media_only_input_keeps_replay_open_without_inventing_text() {
        let image = json!({"type":"image", "media_type":"image/png", "data":"image-data"});
        let file = replay(
            &json!({"relay_history":[{"role":"user","content":[image]}], "live_progress":{"seq":1}}),
        );
        assert_eq!(file["messages"][0]["content"][0], image);
        assert_eq!(file["replay_events"][0]["role"], "system");
        assert_eq!(
            file["replay_events"][0]["content"],
            "No replayable chat text"
        );
    }

    #[test]
    fn commands_and_choices_are_timed_client_rows_never_user_input() {
        let mut view = report();
        view["truncated"] = json!(true);
        view["actions"] = json!([
            {"at_unix_s":20,"action":{"command":"/model"}},
            {"at_unix_s":10,"action":{"setup":"serverless_google"}},
            {"at_unix_s":20,"action":"model_selected"},
            {"at_unix_s":20,"action":{"command":"/model"}},
            {"at_unix_s":21,"action":"shell"},
            {"at_unix_s":u64::MAX,"action":{"command":"/help"}}
        ]);
        let file = replay(&json!({"client_view":view,"relay_history":[
            {"role":"user","content":[{"type":"text","text":"hello"}], "timestamp":"1970-01-01T00:00:15Z"},
            {"role":"user","content":[{"type":"text","text":"<system-reminder>wake</system-reminder>"}]}
        ]}));
        let events = file["replay_events"].as_array().unwrap();
        assert!(
            events
                .iter()
                .all(|row| row["role"] == "system" && row["event"] == "display_message")
        );
        assert_eq!(
            events
                .iter()
                .map(|row| row["content"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "Client action history incomplete",
                "Client choice · Serverless: continue with Google · 00:00:10 UTC",
                "wake",
                "Client command · /model · 00:00:20 UTC",
                "Client choice · Selected a model · 00:00:20 UTC",
                "Client command · /model · 00:00:20 UTC",
                "Client command · ! shell command · 00:00:21 UTC",
                "Client command · /help · time unknown",
            ]
        );
        assert_eq!(file["messages"].as_array().unwrap().len(), 1);
        assert_eq!(file["messages"][0]["content"][0]["text"], "hello");
        assert_eq!(file["created_at"], "1970-01-01T00:00:10Z");
        assert_eq!(file["updated_at"], "1970-01-01T00:00:30Z");
    }

    #[test]
    fn missing_and_invalid_reports_never_supply_display_facts_or_break_chat() {
        let mut invalid = report();
        invalid["actions"] = json!([{"at_unix_s":20,"action":{"command":"/login private"}}]);
        let mut oversized = report();
        oversized["actions"] = json!(vec![
            json!({"at_unix_s":1,"action":"shell"});
            MAX_ACTIONS + 1
        ]);
        let mut zero = report();
        zero["frame"]["cols"] = json!(0);
        for view in [Value::Null, invalid, oversized, zero] {
            let file = replay(
                &json!({"client_view":view, "turns":[{"prompt":"/login", "response":"ok"}]}),
            );
            assert_eq!(file["replay_facts"].get("client_view"), Some(&Value::Null));
            assert_eq!(file["messages"].as_array().unwrap().len(), 2);
            assert_eq!(file["replay_events"], json!([]));
            assert!(!file.to_string().contains("private"));
        }
    }
}
