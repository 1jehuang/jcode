//! Read-only dashboard snapshots. Feed the live suffix through the same event
//! handlers as ordinary replay, but do not synthesize a Done for that suffix.
use super::{
    App, ProcessingStatus, ReplayEvent, ReplayFacts, ReplayRemoteState, apply_replay_event,
};
use crate::protocol::ServerEvent as E;
use crate::serverless::gateway::LiveTurnEvent as L;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

pub(super) struct Updates {
    path: PathBuf,
    last_update: Option<(SystemTime, u64)>,
}

/// Apply dashboard history before the first frame. Ordinary replay retains its
/// timed events and ignores even an inherited update-file environment variable.
pub(super) fn start(app: &mut App, events: &mut Vec<(u64, ReplayEvent)>) -> Option<Updates> {
    let facts = app.replay_facts()?;
    if !facts.snapshot && facts.live_progress.is_none() {
        return None;
    }
    let show_header = facts.snapshot && !facts.background;
    render(app, std::mem::take(events));
    if show_header {
        // Start at the same scrollable header even for long conversations.
        // The first draw tells us whether the entire transcript already fits.
        app.scroll_offset = 0;
        app.auto_scroll_paused = true;
    }
    Some(Updates {
        path: jcode_env::var_os("JCODE_REPLAY_UPDATE_FILE")?.into(),
        last_update: None,
    })
}

impl Updates {
    /// Follow the selected session, not a single turn. A change may be a
    /// client-only action before the first prompt or after the last reply.
    pub(super) fn poll(&mut self, app: &mut App) {
        let Ok(metadata) = std::fs::metadata(&self.path) else {
            return;
        };
        let Ok(modified) = metadata.modified() else {
            return;
        };
        let stamp = (modified, metadata.len());
        if self.last_update != Some(stamp) && refresh(app, &self.path) {
            self.last_update = Some(stamp);
        }
    }
}

pub(super) fn render(app: &mut App, history: Vec<(u64, ReplayEvent)>) {
    // A snapshot is an authoritative replacement, never a delta on top of
    // previously displayed or restored session totals.
    app.reset_session_usage();
    let mut remote = ReplayRemoteState::default();
    let mut turn = 0;
    let mut apply = |app: &mut App, event: ReplayEvent| {
        apply_replay_event(app, &mut remote, &event, &mut turn, None);
    };
    for (_, event) in history {
        apply(app, event);
    }
    let Some(progress) = app
        .replay_facts
        .as_mut()
        .and_then(|f| f.live_progress.take())
    else {
        app.is_processing = false;
        app.status = ProcessingStatus::Idle;
        return;
    };
    apply(
        app,
        ReplayEvent::StartProcessing {
            usage_unavailable: false,
        },
    );
    if let Some(start) = app.replay_facts().and_then(|f| f.turn_started_at) {
        let age = (chrono::Utc::now().timestamp() as u64).saturating_sub(start);
        if let Some(at) = Instant::now().checked_sub(Duration::from_secs(age)) {
            app.processing_started = Some(at);
            app.visible_turn_started = Some(at);
        }
    }
    let mut tools = std::collections::HashMap::new();
    if progress.events.is_empty() && !progress.text.is_empty() {
        apply(
            app,
            ReplayEvent::Server(E::TextDelta {
                text: progress.text,
            }),
        );
    }
    for event in progress.events {
        let event = match event {
            L::Retrying { attempt, max, .. } => E::ConnectionPhase {
                phase: crate::message::ConnectionPhase::Retrying { attempt, max }.to_string(),
            },
            L::RetryRollback { attempt, max } => {
                tools.clear();
                E::RetryRollback { attempt, max }
            }
            L::Text { text } => E::TextDelta { text },
            L::Reasoning { text } => E::ReasoningDelta { text },
            L::ReasoningDone { duration_secs } => E::ReasoningDone { duration_secs },
            L::ToolStart { id, name } => {
                tools.insert(id.clone(), name.clone());
                E::ToolStart { id, name }
            }
            L::ToolInput { id, delta } => E::ToolInput { id, delta },
            L::ToolExec { id } => E::ToolExec {
                name: tools.get(&id).cloned().unwrap_or_else(|| "tool".into()),
                id,
            },
            L::ToolDone {
                id,
                output,
                is_error,
            } => E::ToolDone {
                name: tools.remove(&id).unwrap_or_else(|| "tool".into()),
                id,
                error: is_error.then(|| output.clone()),
                output,
            },
            L::Todos { payload } => {
                app.restore_replay_todos_json(&payload);
                continue;
            }
            L::Interleaved {
                content,
                display_role,
                client_ids,
            } => E::SoftInterruptInjected {
                content,
                client_ids,
                display_role,
                point: String::new(),
                tools_skipped: None,
            },
        };
        apply(app, ReplayEvent::Server(event));
    }
    if progress.input_tokens.is_some() || progress.output_tokens.is_some() {
        // Progress is cumulative for the current request, not a new historical
        // receipt. The wire requires both counters, so flag any placeholder.
        let partial = progress.input_tokens.is_none() || progress.output_tokens.is_none();
        app.handle_server_event(
            E::TokenUsage {
                input: progress.input_tokens.unwrap_or(0),
                output: progress.output_tokens.unwrap_or(0),
                // The gateway's live input already includes cache reads/writes.
                prompt_tokens: progress.input_tokens,
                cache_read_input: None,
                cache_creation_input: None,
                pricing: partial.then_some(crate::protocol::UsagePricingStatus::Partial),
                cache_write_ttls: None,
                effective_budget: None,
            },
            &mut remote,
        );
    }
}

/// Consume only complete atomic replacements. Rebuild from the authoritative
/// snapshot so a completed reply replaces, rather than duplicates, its deltas.
fn refresh(app: &mut App, path: &std::path::Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    #[derive(serde::Deserialize)]
    struct Metadata {
        replay_facts: ReplayFacts,
    }
    let (Ok(session), Ok(mut meta)) = (
        serde_json::from_slice::<crate::session::Session>(&bytes),
        serde_json::from_slice::<Metadata>(&bytes),
    ) else {
        return false;
    };
    if session.id != app.session.id {
        return false;
    }
    let timeline = crate::replay::export_timeline(&session);
    let mut next = App::new_for_replay_silent(session);
    meta.replay_facts.centered_override = app.replay_facts().and_then(|f| f.centered_override);
    next.centered = app.centered;
    next.set_replay_facts(meta.replay_facts);
    next.app_started = app.app_started;
    // Prepared transcript caches outlive the App. Replacing a placeholder or
    // changing a command can keep the message count identical.
    next.display_messages_version = app.display_messages_version.wrapping_add(1);
    render(
        &mut next,
        crate::replay::timeline_to_replay_events(&timeline),
    );
    next.scroll_offset = app.scroll_offset;
    next.auto_scroll_paused = app.auto_scroll_paused;
    *app = next;
    true
}

#[cfg(test)]
#[path = "replay_snapshot_tests.rs"]
mod snapshot_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serverless::gateway::LiveTurnProgress;

    #[tokio::test]
    async fn live_replay_retains_interleave_roles_for_identical_text() {
        let mut app = App::new_for_replay_silent(crate::session::Session::create_with_id(
            "typed_replay".into(),
            None,
            None,
        ));
        let roles = ["system", "background_task", "user"];
        app.set_replay_facts(ReplayFacts {
            live_progress: Some(LiveTurnProgress {
                events: roles
                    .map(|role| L::Interleaved {
                        content: "same text".into(),
                        display_role: Some(role.into()),
                        client_ids: vec![],
                    })
                    .into(),
                ..Default::default()
            }),
            ..Default::default()
        });
        render(&mut app, vec![]);
        assert_eq!(
            app.display_messages()
                .iter()
                .filter(|m| m.content == "same text")
                .map(|m| m.role.as_str())
                .collect::<Vec<_>>(),
            roles
        );
    }

    #[tokio::test]
    async fn live_replay_pins_gateway_todos_and_renders_worker_reply() {
        let receipt = "Swarm wait 1b182cd1-cb68-4341-9b3f-7ec3744add06 satisfied";
        let mut app = App::new_for_replay_silent(crate::session::Session::create_with_id(
            "gateway_test".into(),
            None,
            None,
        ));
        app.set_replay_facts(ReplayFacts {
            live_progress: Some(LiveTurnProgress {
                events: vec![
                    L::Todos {
                        payload: serde_json::json!({"todos":[{"id":"1","content":"Say hello","priority":"high","status":"in_progress"}]}).to_string(),
                    },
                    L::Interleaved {
                        content: "Agent Todo-hello completed their work.\n\nFinal response:\nHi! 👋".into(),
                        display_role: None,
                        client_ids: vec![],
                    },
                    L::Interleaved {
                        content: receipt.into(),
                        display_role: None,
                        client_ids: vec![],
                    },
                ],
                ..Default::default()
            }),
            ..Default::default()
        });
        render(&mut app, vec![]);
        assert!(
            app.display_messages()
                .iter()
                .any(|m| m.role == "swarm" && m.title.as_deref() == Some("Swarm · Todo-hello"))
        );
        assert!(
            app.display_messages()
                .iter()
                .any(|m| m.role == "background_task" && m.content == receipt)
        );
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 32)).unwrap();
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &app))
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(
            screen.contains("Say hello") && screen.contains("Hi!"),
            "{screen}"
        );
        assert!(
            !screen.contains("1b182cd1") && !screen.contains("satisfied"),
            "{screen}"
        );
    }

    #[tokio::test]
    async fn live_replay_rolls_back_only_the_failed_draft() {
        let mut app = App::new_for_replay_silent(crate::session::Session::create_with_id(
            "retry_test".into(),
            None,
            None,
        ));
        app.set_replay_facts(ReplayFacts {
            live_progress: Some(LiveTurnProgress {
                events: vec![
                    L::Text {
                        text: "discard".into(),
                    },
                    L::RetryRollback { attempt: 2, max: 3 },
                    L::Retrying {
                        attempt: 2,
                        max: 3,
                        delay_ms: 1000,
                    },
                    L::Text {
                        text: "replacement".into(),
                    },
                ],
                ..Default::default()
            }),
            ..Default::default()
        });
        render(&mut app, vec![]);
        assert_eq!(app.streaming_text(), "replacement");
        assert!(app.is_processing);
    }

    #[tokio::test]
    async fn live_replay_shows_executing_tool() {
        let mut app = App::new_for_replay_silent(crate::session::Session::create_with_id(
            "tool_test".into(),
            None,
            None,
        ));
        app.set_replay_facts(
            serde_json::from_value(serde_json::json!({
                "live_progress": {"events": [
                    {"kind":"tool_start", "id":"a", "name":"read"},
                    {"kind":"tool_input", "id":"a", "delta":"{}"},
                    {"kind":"tool_exec", "id":"a"}
                ]}
            }))
            .unwrap(),
        );
        render(&mut app, vec![]);
        assert!(app.is_processing);
        assert!(matches!(app.status, ProcessingStatus::RunningTool(ref name) if name == "read"));
    }

    #[tokio::test]
    async fn live_replay_keeps_current_turn_processing_after_history() {
        let reminder = crate::todo::SWARM_PARALLELISM_NUDGE_MESSAGE;
        let summary = crate::todo::auto_poke_display_summary(reminder).unwrap();
        let mut app = App::new_for_replay_silent(crate::session::Session::create_with_id(
            "live_test".into(),
            None,
            None,
        ));
        app.set_replay_facts(ReplayFacts {
            live_progress: Some(LiveTurnProgress {
                text: "partial".into(),
                events: vec![
                    L::Interleaved {
                        content: reminder.into(),
                        display_role: Some("system".into()),
                        client_ids: vec![],
                    },
                    L::Text {
                        text: "partial".into(),
                    },
                ],
                ..Default::default()
            }),
            turn_started_at: Some(chrono::Utc::now().timestamp() as u64 - 30),
            ..Default::default()
        });
        render(
            &mut app,
            vec![
                (
                    0,
                    ReplayEvent::UserMessage {
                        text: "hello".into(),
                    },
                ),
                (0, ReplayEvent::Server(E::Done { id: 1 })),
            ],
        );
        assert!(app.is_processing);
        assert!(matches!(app.status, ProcessingStatus::Streaming));
        assert_eq!(app.streaming_text(), "partial");
        assert!(app.processing_started.unwrap().elapsed().as_secs() >= 30);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 32)).unwrap();
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &app))
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(
            screen.contains("hello") && screen.contains(summary) && screen.contains("partial"),
            "{screen}"
        );
        assert!(screen.chars().any(|c| ('⠁'..='⣿').contains(&c)), "{screen}");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("latest.json");
        let snapshot = serde_json::json!({
            "id": "live_test", "runtime": "serverless", "replay_facts": {},
            "created_at": "2026-12-10T10:00:00Z", "updated_at": "2026-12-10T10:01:00Z",
            "messages": [
                {"id":"msg_00000","role":"user","content":[{"type":"text","text":"hello"}]},
                {"id":"msg_00001","role":"user","content":[{"type":"text","text":reminder}]},
                {"id":"msg_00002","role":"assistant","content":[{"type":"text","text":"finished"}]}
            ]
        });
        std::fs::write(&path, snapshot.to_string()).unwrap();
        assert!(refresh(&mut app, &path));
        assert!(!app.is_processing);
        assert!(matches!(app.status, ProcessingStatus::Idle));
        let rows = app.display_messages();
        assert_eq!(rows.iter().filter(|m| m.role == "user").count(), 1);
        assert_eq!(
            rows.iter()
                .filter(|m| m.role == "system" && m.content == summary)
                .count(),
            1
        );
        assert!(!rows.iter().any(|m| m.content.contains(reminder)));
        assert_eq!(
            app.display_messages
                .iter()
                .filter(|m| m.content == "finished")
                .count(),
            1
        );
        assert!(
            !app.display_messages
                .iter()
                .any(|m| m.content.contains("partial"))
        );
        assert!(app.streaming_text().is_empty());
    }
}
