#![allow(clippy::await_holding_lock)]
use super::*;
use crate::message::{ContentBlock, Message, Role, StreamEvent, ToolDefinition};
use crate::provider::{EventStream, Provider};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

const UNCHANGED_TURNS: usize = 12;

fn open_snapshot() -> todo::followup::TodoSnapshot {
    todo::followup::TodoSnapshot {
        todos: vec![todo::TodoItem {
            id: "remote-task".into(),
            content: "finish remote work".into(),
            status: "pending".into(),
            priority: "high".into(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn enabled_state() -> LoopState {
    LoopState {
        poke_enabled: true,
        policy: todo::followup::FollowUpPolicy::new(true),
        ..Default::default()
    }
}

#[test]
fn persisted_policy_continues_unchanged_todos_across_reload() {
    let mut state = enabled_state();
    let snapshot = open_snapshot();
    for _ in 0..UNCHANGED_TURNS {
        assert!(next_followup(&mut state, &snapshot).follow_up.is_some());
        state = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    }
    let mut progress = snapshot;
    progress.todos[0].content.push_str(" with new progress");
    assert!(next_followup(&mut state, &progress).follow_up.is_some());
}

#[test]
fn failed_followup_preserves_auto_poke_across_reload_and_respects_stop() {
    let mut state = enabled_state();
    let snapshot = open_snapshot();
    assert!(next_followup(&mut state, &snapshot).follow_up.is_some());
    record_followup_error(&mut state, &"502 Bad Gateway");
    state = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(state.poke_enabled);
    assert!(next_followup(&mut state, &snapshot).follow_up.is_some());

    state.poke_enabled = false;
    state.policy.disable();
    state.last_notice = Some("Stopped".into());
    record_followup_error(&mut state, &"502 Bad Gateway");
    assert_eq!(state.last_notice.as_deref(), Some("Stopped"));
    assert!(next_followup(&mut state, &snapshot).follow_up.is_none());
}

#[test]
fn failed_workflow_pauses_even_with_auto_poke_off() {
    let mut state = LoopState {
        workflow: Some(Workflow {
            kind: "refactor".into(),
            plan_only: false,
            focus: None,
            active: true,
        }),
        ..Default::default()
    };
    record_followup_error(&mut state, &"502 Bad Gateway");
    assert!(!state.workflow.as_ref().unwrap().active);
    assert!(state.last_notice.unwrap().contains("/refactor resume"));
}

#[test]
fn paused_plan_and_unregistered_sessions_never_continue() {
    let snapshot = open_snapshot();
    assert!(
        next_followup(&mut LoopState::default(), &snapshot)
            .follow_up
            .is_none()
    );
    for (active, plan_only) in [(false, false), (true, true)] {
        let mut state = enabled_state();
        state.workflow = Some(Workflow {
            kind: "improve".into(),
            active,
            plan_only,
            focus: None,
        });
        let decision = next_followup(&mut state, &snapshot);
        assert!(decision.follow_up.is_none());
        let reason = if active { "plan-only" } else { "stopped" };
        assert!(decision.notice.unwrap().contains(reason));
        assert!(
            next_followup(&mut state, &Default::default())
                .notice
                .is_none()
        );
    }
}

#[test]
fn delegated_work_waits_without_nagging_the_root_or_hiding_independent_work() {
    let mut snapshot = open_snapshot();
    let mut state = enabled_state();
    snapshot.todos[0].assigned_to = Some("worker".into());
    snapshot.running_workers.push("worker".into());
    for _ in 0..5 {
        assert!(next_followup(&mut state, &snapshot).follow_up.is_none());
    }
    let mut independent = open_snapshot().todos.remove(0);
    independent.content = "root work".into();
    snapshot.todos.push(independent);
    let message = next_followup(&mut state, &snapshot)
        .follow_up
        .unwrap()
        .message;
    assert!(message.contains("root work"));
    assert!(!message.contains("finish remote work"));
    snapshot.running_workers.clear();
    assert!(
        next_followup(&mut state, &snapshot)
            .follow_up
            .unwrap()
            .message
            .contains("finish remote work")
    );
}

#[test]
fn blockers_and_running_tasks_pause_continuation() {
    let mut snapshot = open_snapshot();
    let mut state = enabled_state();
    snapshot.todos[0].waiting_on = vec!["task-remote".into()];
    snapshot.running_background_tasks = vec!["task-remote".into()];
    for _ in 0..10 {
        assert!(next_followup(&mut state, &snapshot).follow_up.is_none());
    }
    snapshot.running_background_tasks.clear();
    assert!(next_followup(&mut state, &snapshot).follow_up.is_some());
    snapshot.todos[0].requires_user_auth = Some(todo::TodoUserAuth {
        reason: "Owner must approve access".into(),
    });
    assert!(next_followup(&mut state, &snapshot).follow_up.is_none());
    snapshot.todos[0].requires_user_auth = None;
    assert!(next_followup(&mut state, &snapshot).follow_up.is_some());
    snapshot.goals = vec![todo::TodoGoal {
        cannot_complete: Some("Target host was decommissioned".into()),
        ..Default::default()
    }];
    assert!(next_followup(&mut state, &snapshot).follow_up.is_none());
    snapshot.goals.clear();
    assert!(next_followup(&mut state, &snapshot).follow_up.is_some());
}

#[test]
fn state_files_are_session_scoped_and_invalid_ids_cannot_escape() {
    let root = tempfile::tempdir().unwrap();
    let first = state_path_at(root.path(), "session_remote-a").unwrap();
    let second = state_path_at(root.path(), "session_remote-b").unwrap();
    crate::storage::write_json(&first, &enabled_state()).unwrap();
    assert!(read_state(&first).unwrap().poke_enabled);
    assert!(!read_state(&second).unwrap().poke_enabled);
    for bad in [
        "",
        "..",
        "../session",
        "/absolute",
        "session/name",
        "session\\name",
    ] {
        assert!(state_path_at(root.path(), bad).is_err(), "{bad}");
    }
    let corrupt = root.path().join("corrupt.json");
    std::fs::write(&corrupt, "not json").unwrap();
    assert!(read_state(&corrupt).is_err());
    let unsupported = root.path().join("future.json");
    let mut future = enabled_state();
    future.version = 99;
    crate::storage::write_json(&unsupported, &future).unwrap();
    assert!(read_state(&unsupported).is_err());
}

#[test]
fn launch_prompts_keep_plan_and_refactor_review_semantics() {
    for kind in ["improve", "refactor"] {
        let mut workflow = Workflow {
            kind: kind.into(),
            plan_only: true,
            focus: Some("parser".into()),
            active: true,
        };
        let prompt = launch_prompt(&workflow, false);
        assert!(prompt.contains("Do not edit files"));
        assert!(prompt.contains("parser"));
        workflow.plan_only = false;
        let prompt = launch_prompt(&workflow, true);
        assert!(prompt.contains("Resume the persisted"));
        assert!(prompt.contains("validate meaningful changes"));
        if kind == "refactor" {
            assert!(prompt.contains("independent read-only review"));
        }
    }
    assert!(!handles("improvement"));
    assert!(!handles("refactoring"));
    for command in ["poke", "improve", "refactor", "fix"] {
        assert!(handles(command));
    }
}

/// How a working (non-idle) test turn does its tool work.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Work {
    /// A provider-executed tool: `ToolUse` and `ToolResult` in the transcript.
    #[default]
    ProviderTool,
    /// A native tool callback (Cursor): runs a tool but leaves no transcript entry.
    NativeCallback,
    /// A hosted tool such as a web search, saved as a `ProviderNative` item.
    Hosted,
}

#[derive(Clone, Default)]
struct RecordingProvider {
    calls: Arc<AtomicUsize>,
    progress_session: Arc<std::sync::Mutex<Option<String>>>,
    progress_turns: usize,
    /// Turns (by 1-based call number) answered with text only, like a model
    /// waiting for the user. Every other turn runs a tool, as real work does
    /// even when it leaves the todo list unchanged.
    idle: Option<fn(usize) -> bool>,
    work: Work,
    native: Option<crate::provider::NativeToolResultSender>,
}

#[async_trait::async_trait]
impl Provider for RecordingProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        // End the test campaign explicitly, not via a runtime retry limit.
        if call > self.progress_turns && (call - self.progress_turns) % UNCHANGED_TURNS == 0 {
            let session = self.progress_session.lock().unwrap();
            todo::save_todos(session.as_deref().expect("test session"), &[])?;
        } else if call <= self.progress_turns {
            if let Some(session_id) = self.progress_session.lock().unwrap().as_ref() {
                let mut snapshot = open_snapshot();
                snapshot.todos[0].content =
                    format!("Complete remaining campaign work after step {call}");
                todo::save_todos(session_id, &snapshot.todos)?;
            }
        }
        let mut events = Vec::new();
        let id = format!("work-{call}");
        match self.work {
            _ if self.idle.is_some_and(|idle| idle(call)) => {}
            Work::ProviderTool => events.extend([
                StreamEvent::ToolUseStart {
                    id: id.clone(),
                    name: "provider_owned_work".into(),
                },
                StreamEvent::ToolInputDelta("{}".into()),
                StreamEvent::ToolUseEnd,
                StreamEvent::ToolResult {
                    tool_use_id: id,
                    content: "done".into(),
                    is_error: false,
                },
            ]),
            Work::NativeCallback => events.push(StreamEvent::NativeToolCall {
                request_id: id,
                tool_name: "native_work".into(),
                input: json!({}),
            }),
            Work::Hosted => events.push(StreamEvent::ProviderNative {
                provider: "anthropic".into(),
                item: json!({
                    "type": "server_tool_use",
                    "id": id,
                    "name": "web_search",
                    "input": {"query": "release notes"}
                }),
            }),
        }
        events.extend([
            StreamEvent::TextDelta("A real remote model turn completed.".into()),
            StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".into()),
            },
        ]);
        Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
    }
    fn name(&self) -> &str {
        "remote-loop-test"
    }
    fn handles_tools_internally(&self) -> bool {
        true
    }
    fn native_result_sender(&self) -> Option<crate::provider::NativeToolResultSender> {
        self.native.clone()
    }
    fn supports_compaction(&self) -> bool {
        false
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

struct RestoreHome(Option<std::ffi::OsString>);
impl Drop for RestoreHome {
    fn drop(&mut self) {
        if let Some(home) = &self.0 {
            crate::env::set_var("JCODE_HOME", home);
        } else {
            crate::env::remove_var("JCODE_HOME");
        }
        crate::config::Config::invalidate_cache();
    }
}

#[tokio::test]
async fn remote_campaign_continues_past_ten_unchanged_turns_until_clear() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
    crate::env::set_var("JCODE_HOME", home.path());
    crate::config::Config::invalidate_cache();
    let calls = Arc::new(AtomicUsize::new(0));
    let progress_session = Arc::new(std::sync::Mutex::new(None));
    // Allocate a session first so the provider can publish durable progress
    // exactly as a model's todo tool would during each real continuation.
    let mut agent = Agent::new_with_initial_working_dir(
        Arc::new(RecordingProvider {
            calls: Arc::clone(&calls),
            progress_session: Arc::clone(&progress_session),
            progress_turns: 40,
            ..Default::default()
        }),
        crate::tool::Registry::empty(),
        home.path().to_str(),
    );
    let session_id = agent.session_id().to_string();
    *progress_session.lock().unwrap() = Some(session_id.clone());
    todo::save_todos(&session_id, &open_snapshot().todos).unwrap();
    initialize_remote_session(&session_id, true).unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    drop(rx);
    run_followups(&mut agent, tx.clone()).await.unwrap();
    let expected_turns = 40 + UNCHANGED_TURNS;
    assert_eq!(calls.load(Ordering::SeqCst), expected_turns);
    let state = read_state(&state_path(&session_id).unwrap()).unwrap();
    assert!(state.poke_enabled, "productive work must not disable poke");
    assert_eq!(state.turns, expected_turns as u64);
    initialize_remote_session(&session_id, true).unwrap();
    run_followups(&mut agent, tx).await.unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        expected_turns,
        "cleared todos stay quiet on reattach"
    );
}

#[tokio::test]
async fn delegated_work_durable_await_survives_process_task_refresh() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
    crate::env::set_var("JCODE_HOME", home.path());
    crate::config::Config::invalidate_cache();
    let provider = RecordingProvider::default();
    let mut agent = Agent::new_with_initial_working_dir(
        Arc::new(provider.clone()),
        crate::tool::Registry::empty(),
        home.path().to_str(),
    );
    let session = agent.session_id().to_owned();
    *provider.progress_session.lock().unwrap() = Some(session.clone());
    let key = format!("loop-{session}");
    let wait = todo::await_dependency::dependency_id(&key, 1);
    let path = crate::storage::runtime_dir()
        .join(todo::await_dependency::STATE_DIR)
        .join(format!("{key}.json"));
    crate::storage::write_json_fast(&path, &json!({"key":key,"session_id":session,"created_at_unix_ms":1,"deadline_unix_ms":u64::MAX,"background":true})).unwrap();
    let mut todos = open_snapshot().todos;
    todos[0].waiting_on = vec![wait];
    todo::save_todos(&session, &todos).unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    run_followups(&mut agent, tx.clone()).await.unwrap();
    std::fs::remove_file(path).unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    run_followups(&mut agent, tx).await.unwrap();
    assert!(provider.calls.load(Ordering::SeqCst) > 0);
}

#[tokio::test]
async fn ordinary_session_enables_real_followups_without_client_opt_in() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
    crate::env::set_var("JCODE_HOME", home.path());
    crate::config::Config::invalidate_cache();
    let provider = RecordingProvider::default();
    let mut agent = Agent::new_with_initial_working_dir(
        Arc::new(provider.clone()),
        crate::tool::Registry::empty(),
        home.path().to_str(),
    );
    let session_id = agent.session_id().to_string();
    *provider.progress_session.lock().unwrap() = Some(session_id.clone());
    todo::save_todos(&session_id, &open_snapshot().todos).unwrap();
    assert!(!state_path(&session_id).unwrap().exists());
    let (tx, rx) = mpsc::unbounded_channel();
    // The daemon must continue with no observer attached and without a
    // client-specific subscription or an explicit /poke command.
    drop(rx);
    run_followups(&mut agent, tx.clone()).await.unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), UNCHANGED_TURNS);
    let persisted = std::fs::read(state_path(&session_id).unwrap()).unwrap();
    initialize_remote_session(&session_id, true).unwrap();
    assert_eq!(
        std::fs::read(state_path(&session_id).unwrap()).unwrap(),
        persisted
    );
    run_followups(&mut agent, tx.clone()).await.unwrap();
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        UNCHANGED_TURNS,
        "reattaching must not restart cleared work"
    );

    control(&session_id, "poke", &["off".into()])
        .unwrap()
        .unwrap();
    initialize_remote_session(&session_id, true).unwrap();
    assert!(
        !read_state(&state_path(&session_id).unwrap())
            .unwrap()
            .poke_enabled
    );
    run_followups(&mut agent, tx.clone()).await.unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), UNCHANGED_TURNS);

    todo::save_todos(&session_id, &open_snapshot().todos).unwrap();
    // Arming needs no Agent lock and does not launch an overlapping turn.
    assert!(
        control_for_turn(&session_id, "poke", &[], false)
            .unwrap()
            .is_none()
    );
    let (data, message) = control_for_turn(&session_id, "poke", &[], true)
        .unwrap()
        .unwrap();
    assert!(message.contains("next turn boundary"));
    assert_eq!(data["poke_enabled"], true);
    assert!(data.get("next_prompt").is_none());
    run_followups(&mut agent, tx).await.unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2 * UNCHANGED_TURNS);

    initialize_remote_session("remote-disabled", false).unwrap();
    initialize_remote_session("remote-disabled", true).unwrap();
    assert!(
        !read_state(&state_path("remote-disabled").unwrap())
            .unwrap()
            .poke_enabled
    );
}

#[tokio::test]
async fn legacy_related_directions_do_not_dispatch_a_review_across_daemon_reload() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
    crate::env::set_var("JCODE_HOME", home.path());
    crate::config::Config::invalidate_cache();
    let provider = RecordingProvider::default();
    let mut agent = Agent::new_with_initial_working_dir(
        Arc::new(provider.clone()),
        crate::tool::Registry::empty(),
        home.path().to_str(),
    );
    let session = agent.session_id().to_owned();
    let mut s = open_snapshot();
    s.todos[0].status = "completed".into();
    s.plan.future_work.push(todo::FutureDirection {
        name: "Confirm target readback".into(),
        relevance: todo::IntentRelevance::Related,
        promoted_in: None,
    });
    todo::save_todos(&session, &s.todos).unwrap();
    todo::save_plan(&session, &s.plan).unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    initialize_remote_session(&session, true).unwrap();
    run_followups(&mut agent, tx.clone()).await.unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    // A changed assessment resets the final-response latch, but must not
    // turn a historical direction into a fresh model request.
    s.plan.title = Some("Updated".into());
    todo::save_plan(&session, &s.plan).unwrap();
    initialize_remote_session(&session, true).unwrap();
    run_followups(&mut agent, tx).await.unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn undelivered_goal_continues_once_after_last_attempt_finishes() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
    crate::env::set_var("JCODE_HOME", home.path());
    crate::config::Config::invalidate_cache();
    let provider = RecordingProvider::default();
    let mut agent = Agent::new_with_initial_working_dir(
        Arc::new(provider.clone()),
        crate::tool::Registry::empty(),
        home.path().to_str(),
    );
    let session = agent.session_id().to_owned();
    let mut s = open_snapshot();
    s.todos[0].status = "completed".into();
    todo::save_todos(&session, &s.todos).unwrap();
    todo::save_goals(
        &session,
        &[todo::TodoGoal {
            delivery_state: Some(todo::DeliveryState::Undelivered),
            verification_state: Some(todo::VerificationState::CheckedEndToEnd),
            ..Default::default()
        }],
    )
    .unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    drop(rx);
    run_followups(&mut agent, tx.clone()).await.unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    initialize_remote_session(&session, true).unwrap();
    run_followups(&mut agent, tx).await.unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn ordinary_session_respects_host_default_off_and_explicit_on() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
    crate::env::set_var("JCODE_HOME", home.path());
    std::fs::write(
        home.path().join("config.toml"),
        "[features]\nauto_poke = false\n",
    )
    .unwrap();
    crate::config::Config::invalidate_cache();
    let provider = RecordingProvider::default();
    let mut agent = Agent::new_with_initial_working_dir(
        Arc::new(provider.clone()),
        crate::tool::Registry::empty(),
        home.path().to_str(),
    );
    let session_id = agent.session_id().to_string();
    *provider.progress_session.lock().unwrap() = Some(session_id.clone());
    todo::save_todos(&session_id, &open_snapshot().todos).unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    run_followups(&mut agent, tx.clone()).await.unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert!(
        !read_state(&state_path(&session_id).unwrap())
            .unwrap()
            .poke_enabled
    );
    assert!(
        matches!(rx.try_recv(), Ok(ServerEvent::Notification { message, .. }) if message.contains("Auto-poke skipped: auto-poke is off"))
    );

    control(&session_id, "poke", &["on".into()])
        .unwrap()
        .unwrap();
    run_followups(&mut agent, tx).await.unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), UNCHANGED_TURNS);
    let mut notices = 0;
    while let Ok(event) = rx.try_recv() {
        match event {
            ServerEvent::Notification { from_name, .. }
                if from_name.as_deref() == Some("daemon continuation") =>
            {
                notices += 1
            }
            ServerEvent::Done { .. } => panic!("internal continuation must not publish Done"),
            _ => {}
        }
    }
    assert_eq!(
        notices, UNCHANGED_TURNS,
        "observers see every daemon-owned continuation"
    );
}

#[tokio::test]
async fn cancelled_session_does_not_restart_for_unfinished_todos() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
    crate::env::set_var("JCODE_HOME", home.path());
    crate::config::Config::invalidate_cache();
    let provider = RecordingProvider::default();
    let mut agent = Agent::new_with_initial_working_dir(
        Arc::new(provider.clone()),
        crate::tool::Registry::empty(),
        home.path().to_str(),
    );
    let session_id = agent.session_id().to_string();
    *provider.progress_session.lock().unwrap() = Some(session_id.clone());
    todo::save_todos(&session_id, &open_snapshot().todos).unwrap();
    agent.request_graceful_shutdown();
    let (tx, mut rx) = mpsc::unbounded_channel();
    run_followups(&mut agent, tx).await.unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        read_state(&state_path(&session_id).unwrap()).unwrap().turns,
        0
    );
    assert!(
        matches!(rx.try_recv(), Ok(ServerEvent::Notification { message, .. }) if message.contains("turn was interrupted"))
    );
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn remote_loop_runtime_executes_turns_persists_controls_and_recovers_actual_context() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
    crate::env::set_var("JCODE_HOME", home.path());
    crate::config::Config::invalidate_cache();
    let provider = RecordingProvider {
        progress_turns: 1,
        ..Default::default()
    };
    let mut agent = Agent::new_with_initial_working_dir(
        Arc::new(provider.clone()),
        crate::tool::Registry::empty(),
        home.path().to_str(),
    );
    let session_id = agent.session_id().to_string();
    let (tx, _rx) = mpsc::unbounded_channel();
    *provider.progress_session.lock().unwrap() = Some(session_id.clone());
    // Ordinary sessions now delegate to the daemon without a special subscribe.
    // Disable explicitly here so the workflow assertions below start fresh.
    control(&session_id, "poke", &["off".into()])
        .unwrap()
        .unwrap();
    todo::save_todos(&session_id, &open_snapshot().todos).unwrap();
    run_followups(&mut agent, tx.clone()).await.unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert!(state_path(&session_id).unwrap().exists());

    let (start, _) = execute(&mut agent, "improve", &["parser reliability".into()])
        .await
        .unwrap();
    assert!(
        start["next_prompt"]
            .as_str()
            .unwrap()
            .contains("parser reliability")
    );
    super::super::turn_failover::process_locked_message_with_server_failover(
        &mut agent,
        start["next_prompt"].as_str().unwrap(),
        vec![],
        None,
        tx.clone(),
    )
    .await
    .unwrap();
    // One launch plus the follow-ups until the provider clears work.
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1 + UNCHANGED_TURNS);
    run_followups(&mut agent, tx.clone()).await.unwrap();
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        1 + UNCHANGED_TURNS,
        "cleared work stays quiet"
    );

    todo::save_todos(&session_id, &open_snapshot().todos).unwrap();
    // Busy-safe controls take only a session ID and work while Agent is locked.
    let agent_lock = tokio::sync::Mutex::new(agent);
    let mut guard = agent_lock.lock().await;
    let (status, _) = control(&session_id, "improve", &["status".into()])
        .unwrap()
        .unwrap();
    assert_eq!(status["workflow"]["focus"], "parser reliability");
    assert_eq!(status["todos"][0]["id"], "remote-task");
    control(&session_id, "improve", &["stop".into()])
        .unwrap()
        .unwrap();
    assert!(
        !read_state(&state_path(&session_id).unwrap())
            .unwrap()
            .workflow
            .unwrap()
            .active
    );
    run_followups(&mut guard, tx.clone()).await.unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1 + UNCHANGED_TURNS);
    let (resumed, _) = execute(&mut guard, "improve", &["resume".into()])
        .await
        .unwrap();
    assert!(
        resumed["next_prompt"]
            .as_str()
            .unwrap()
            .contains("parser reliability")
    );
    let (plan, _) = execute(
        &mut guard,
        "refactor",
        &["plan".into(), "boundaries".into()],
    )
    .await
    .unwrap();
    assert!(
        plan["next_prompt"]
            .as_str()
            .unwrap()
            .contains("Do not edit files")
    );
    run_followups(&mut guard, tx.clone()).await.unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1 + UNCHANGED_TURNS);
    // Stopping an unrelated workflow must not clobber the active refactor.
    control(&session_id, "improve", &["stop".into()])
        .unwrap()
        .unwrap();
    assert!(
        read_state(&state_path(&session_id).unwrap())
            .unwrap()
            .workflow
            .unwrap()
            .active
    );
    assert!(
        execute(
            &mut guard,
            "refactor",
            &["resume".into(), "unexpected".into()]
        )
        .await
        .is_err()
    );
    assert!(execute(&mut guard, "poke", &["typo".into()]).await.is_err());
    assert!(execute(&mut guard, "fix", &["wipe".into()]).await.is_err());

    // /fix performs real tool-pair repair, preserves session and history, and
    // does not ask the model to pretend to recover runtime state.
    guard.add_message(
        Role::Assistant,
        vec![ContentBlock::ToolUse {
            id: "interrupted-call".into(),
            name: "bash".into(),
            input: json!({"command": "true"}),
            thought_signature: None,
        }],
    );
    let before = guard.message_count();
    let calls_before_fix = provider.calls.load(Ordering::SeqCst);
    let (fixed, _) = execute(&mut guard, "fix", &[]).await.unwrap();
    assert_eq!(fixed["session_id"], session_id);
    assert_eq!(fixed["repaired_tool_outputs"], 1);
    assert_eq!(fixed["history_preserved"], true);
    assert!(guard.message_count() >= before);
    assert_eq!(provider.calls.load(Ordering::SeqCst), calls_before_fix);
    let (fixed_again, _) = execute(&mut guard, "fix", &[]).await.unwrap();
    assert_eq!(fixed_again["repaired_tool_outputs"], 0);

    let other = "session_other_remote";
    let (other_status, _) = control(other, "poke", &["status".into()]).unwrap().unwrap();
    assert_eq!(other_status["poke_enabled"], false);
    assert!(!state_path(other).unwrap().exists(), "status is read-only");
}

#[test]
fn poke_pause_rearms_on_next_user_turn_while_explicit_off_stays_off() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
    crate::env::set_var("JCODE_HOME", home.path());

    let session_id = "session_escape_rearm_test";
    initialize_remote_session(session_id, true).unwrap();
    todo::save_todos(session_id, &open_snapshot().todos).unwrap();
    assert!(
        read_state(&state_path(session_id).unwrap())
            .unwrap()
            .poke_enabled
    );

    // Escape pauses auto-poke for the cancelled turn and records pause metadata.
    let (paused, _) = control(session_id, "poke", &["pause".into()])
        .unwrap()
        .unwrap();
    assert_eq!(paused["poke_enabled"], false);
    let state = read_state(&state_path(session_id).unwrap()).unwrap();
    let paused_at = state.paused_at_unix_secs.unwrap();
    let initial_fp = state.paused_todo_fingerprint.clone();
    assert!(!state.poke_enabled);
    assert!(state.rearm_on_user_turn);
    assert!(!state.user_prompt_since_pause);

    // Timeout alone without a user prompt does NOT re-arm.
    let mut no_prompt_state = state.clone();
    assert!(
        maybe_rearm_paused_state(
            session_id,
            &mut no_prompt_state,
            paused_at + INTERRUPT_PAUSE_REARM_SECS,
            initial_fp.as_deref()
        )
        .is_none()
    );
    assert!(!no_prompt_state.poke_enabled);

    // A user prompt alone before the 5-minute timeout does NOT re-arm yet,
    // but marks user_prompt_since_pause = true.
    assert!(!rearm_on_user_turn(session_id).unwrap());
    let mut state = read_state(&state_path(session_id).unwrap()).unwrap();
    assert!(!state.poke_enabled);
    assert!(state.user_prompt_since_pause);

    // Once 5 minutes have elapsed AND a user prompt has been sent, it re-arms.
    assert!(
        maybe_rearm_paused_state(
            session_id,
            &mut state,
            paused_at + 10,
            initial_fp.as_deref()
        )
        .is_none()
    );
    assert_eq!(
        maybe_rearm_paused_state(
            session_id,
            &mut state,
            paused_at + INTERRUPT_PAUSE_REARM_SECS,
            initial_fp.as_deref()
        ),
        Some("pause_timeout_and_user_turn")
    );
    assert!(state.poke_enabled);
    assert!(!state.rearm_on_user_turn);
    assert!(!state.user_prompt_since_pause);

    // Explicit /poke off stays off even after user prompt and timeout.
    control(session_id, "poke", &["on".into()])
        .unwrap()
        .unwrap();
    let (stopped, _) = control(session_id, "poke", &["off".into()])
        .unwrap()
        .unwrap();
    assert_eq!(stopped["poke_enabled"], false);
    assert!(!rearm_on_user_turn(session_id).unwrap());
    let state = read_state(&state_path(session_id).unwrap()).unwrap();
    assert!(!state.poke_enabled);
    assert!(!state.rearm_on_user_turn);

    // Pausing when already off does not arm re-enable.
    control(session_id, "poke", &["pause".into()])
        .unwrap()
        .unwrap();
    assert!(!rearm_on_user_turn(session_id).unwrap());
    assert!(
        !read_state(&state_path(session_id).unwrap())
            .unwrap()
            .poke_enabled
    );

    // Todo update after Escape re-arms immediately regardless of timeout.
    control(session_id, "poke", &["on".into()])
        .unwrap()
        .unwrap();
    control(session_id, "poke", &["pause".into()])
        .unwrap()
        .unwrap();
    let mut state = read_state(&state_path(session_id).unwrap()).unwrap();
    assert_eq!(
        maybe_rearm_paused_state(
            session_id,
            &mut state,
            paused_at + 1,
            Some("[{\"changed\":true}]")
        ),
        Some("todos_updated_after_interrupt")
    );
    assert!(state.poke_enabled);
}

#[test]
fn only_tool_calls_or_results_count_as_turn_activity() {
    let stored = |id: &str, block: ContentBlock| crate::session::StoredMessage {
        id: id.into(),
        role: Role::Assistant,
        content: vec![block].into(),
        display_role: None,
        timestamp: None,
        tool_duration_ms: None,
        token_usage: None,
    };
    let text = stored(
        "a",
        ContentBlock::Text {
            text: "Do you approve the plan?".into(),
            cache_control: None,
        },
    );
    let tool = stored(
        "b",
        ContentBlock::ToolUse {
            id: "call".into(),
            name: "bash".into(),
            input: json!({"command": "true"}),
            thought_signature: None,
        },
    );
    let history = vec![tool.clone(), text.clone(), text];
    assert!(messages_since_hold_no_tool_activity(&history, 1));
    assert!(messages_since_hold_no_tool_activity(&history, 3));
    assert!(!messages_since_hold_no_tool_activity(&history, 0));
    // History shrank during the turn (compaction): never call that idle.
    assert!(!messages_since_hold_no_tool_activity(&history, 4));
    // A hosted tool (web search) is saved as a provider-native item.
    let hosted = stored(
        "c",
        ContentBlock::ProviderNative {
            provider: "anthropic".into(),
            item: json!({"type": "server_tool_use", "id": "srv", "name": "web_search"}),
        },
    );
    let history = vec![history[1].clone(), hosted];
    assert!(!messages_since_hold_no_tool_activity(&history, 0));
}

/// Real work through a path the transcript may not show must keep poking.
async fn assert_work_keeps_poking(work: Work) {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
    crate::env::set_var("JCODE_HOME", home.path());
    crate::config::Config::invalidate_cache();
    let (native, _results) = tokio::sync::mpsc::channel(4 * UNCHANGED_TURNS);
    let provider = RecordingProvider {
        work,
        native: Some(native),
        ..Default::default()
    };
    let mut agent = Agent::new_with_initial_working_dir(
        Arc::new(provider.clone()),
        crate::tool::Registry::empty(),
        home.path().to_str(),
    );
    let session_id = agent.session_id().to_string();
    *provider.progress_session.lock().unwrap() = Some(session_id.clone());
    todo::save_todos(&session_id, &open_snapshot().todos).unwrap();
    initialize_remote_session(&session_id, true).unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    run_followups(&mut agent, tx).await.unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), UNCHANGED_TURNS);
    let transcript_tools = agent
        .messages()
        .iter()
        .flat_map(|m| m.content.iter())
        .filter(|block| matches!(block, ContentBlock::ToolUse { .. }))
        .count();
    // Each path really bypasses ToolUse, so only the new checks can see it.
    assert_eq!(transcript_tools, 0);
    if work == Work::NativeCallback {
        assert_eq!(agent.native_tool_calls(), UNCHANGED_TURNS as u64);
    }
}

#[tokio::test]
async fn native_tool_callbacks_count_as_work() {
    assert_work_keeps_poking(Work::NativeCallback).await;
}

#[tokio::test]
async fn hosted_tools_count_as_work() {
    assert_work_keeps_poking(Work::Hosted).await;
}

#[tokio::test]
async fn idle_answers_to_pokes_stop_until_the_next_request() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
    crate::env::set_var("JCODE_HOME", home.path());
    crate::config::Config::invalidate_cache();
    // Three turns move the todo list without a tool call, then the model only
    // answers in text, as one waiting for the user's approval does.
    let provider = RecordingProvider {
        progress_turns: 3,
        idle: Some(|_| true),
        ..Default::default()
    };
    let mut agent = Agent::new_with_initial_working_dir(
        Arc::new(provider.clone()),
        crate::tool::Registry::empty(),
        home.path().to_str(),
    );
    let session_id = agent.session_id().to_string();
    *provider.progress_session.lock().unwrap() = Some(session_id.clone());
    todo::save_todos(&session_id, &open_snapshot().todos).unwrap();
    initialize_remote_session(&session_id, true).unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    run_followups(&mut agent, tx.clone()).await.unwrap();
    let expected = 3 + usize::from(MAX_IDLE_TODO_POKES);
    assert_eq!(provider.calls.load(Ordering::SeqCst), expected);
    let mut stop_notices = 0;
    while let Ok(event) = rx.try_recv() {
        if let ServerEvent::Notification { message, .. } = event
            && message == IDLE_TODO_POKES_NOTICE
        {
            stop_notices += 1;
        }
    }
    assert_eq!(stop_notices, 1, "the user is told why poking stopped");
    let state = read_state(&state_path(&session_id).unwrap()).unwrap();
    assert!(state.poke_enabled, "stopping for the user is not /poke off");
    assert_eq!(state.last_notice.as_deref(), Some(IDLE_TODO_POKES_NOTICE));

    // The next request (the user's reply) gets a fresh, still bounded count.
    run_followups(&mut agent, tx).await.unwrap();
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        expected + usize::from(MAX_IDLE_TODO_POKES)
    );
}

#[tokio::test]
async fn an_idle_answer_between_working_turns_keeps_poking() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
    crate::env::set_var("JCODE_HOME", home.path());
    crate::config::Config::invalidate_cache();
    let provider = RecordingProvider {
        idle: Some(|call| call % 2 == 1),
        ..Default::default()
    };
    let mut agent = Agent::new_with_initial_working_dir(
        Arc::new(provider.clone()),
        crate::tool::Registry::empty(),
        home.path().to_str(),
    );
    let session_id = agent.session_id().to_string();
    *provider.progress_session.lock().unwrap() = Some(session_id.clone());
    todo::save_todos(&session_id, &open_snapshot().todos).unwrap();
    initialize_remote_session(&session_id, true).unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    run_followups(&mut agent, tx).await.unwrap();
    // Work resets the count, so poking runs until the provider clears the list.
    assert_eq!(provider.calls.load(Ordering::SeqCst), UNCHANGED_TURNS);
}
