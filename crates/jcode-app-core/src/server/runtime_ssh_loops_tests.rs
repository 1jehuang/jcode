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

#[derive(Clone, Default)]
struct RecordingProvider {
    calls: Arc<AtomicUsize>,
    tool_free_calls: &'static [usize],
    policy_failures: &'static [usize],
    owns_agent_loop: bool,
    progress_session: Arc<std::sync::Mutex<Option<String>>>,
    progress_turns: usize,
    block_first_stream: Option<Arc<tokio::sync::Notify>>,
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
        if self.policy_failures.contains(&call) {
            bail!("invalid_request (cyber_policy): flagged on call {call}");
        }
        if call == 1
            && let Some(blocked) = self.block_first_stream.clone()
        {
            return Ok(Box::pin(futures::stream::once(async move {
                blocked.notify_one();
                std::future::pending::<Result<StreamEvent>>().await
            })));
        }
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
        if !self.tool_free_calls.contains(&call) {
            // Relay a completed tool round and then a text-only final message,
            // as the serverless client does. The todo list need not change.
            let id = format!("call-{call}");
            events.extend([
                Ok(StreamEvent::ToolUseStart {
                    id: id.clone(),
                    name: "read".into(),
                }),
                Ok(StreamEvent::ToolInputDelta("{}".into())),
                Ok(StreamEvent::ToolUseEnd),
                Ok(StreamEvent::ToolResult {
                    tool_use_id: id,
                    content: "result".into(),
                    is_error: call == 3,
                }),
            ]);
        }
        events.extend([
            Ok(StreamEvent::TextDelta(
                "A real remote model turn completed.".into(),
            )),
            Ok(StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".into()),
            }),
        ]);
        Ok(Box::pin(futures::stream::iter(events)))
    }
    fn name(&self) -> &str {
        "remote-loop-test"
    }
    fn owns_agent_loop(&self) -> bool {
        self.owns_agent_loop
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
async fn two_tool_free_pokes_stop_only_this_request_and_a_tool_resets_the_streak() {
    use super::super::turn_failover::process_locked_message_with_server_failover as run;
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider = RecordingProvider {
        // User, no tool, failed tool, no tool, no tool. Then a new user and two pokes.
        tool_free_calls: &[1, 2, 4, 5, 6, 7, 8],
        ..Default::default()
    };
    let mut agent = Agent::new(Arc::new(provider.clone()), crate::tool::Registry::empty());
    let session = agent.session_id().to_owned();
    *provider.progress_session.lock().unwrap() = Some(session.clone());
    initialize_remote_session(&session, true).unwrap();
    let todos = open_snapshot().todos;
    todo::save_todos(&session, &todos).unwrap();
    for (input, expected_calls, expected_pokes) in [("start", 5, 4), ("continue", 8, 6)] {
        let (tx, mut rx) = mpsc::unbounded_channel();
        run(&mut agent, input, vec![], None, tx).await.unwrap();
        assert_eq!(provider.calls.load(Ordering::SeqCst), expected_calls);
        let state = read_state(&state_path(&session).unwrap()).unwrap();
        assert_eq!(state.turns, expected_pokes);
        assert!(state.poke_enabled);
        assert_eq!(
            state.last_notice.as_deref(),
            Some(todo::TOOL_FREE_POKE_NOTICE)
        );
        assert_eq!(todo::load_todos(&session).unwrap(), todos);
        let mut notices = 0;
        while let Ok(event) = rx.try_recv() {
            if matches!(event, ServerEvent::Notification { message, .. } if message == todo::TOOL_FREE_POKE_NOTICE)
            {
                notices += 1;
            }
        }
        assert_eq!(notices, 1);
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
async fn terminal_split_keeps_inherited_todos_idle_until_explicit_poke() {
    use super::super::client_actions::handle_split;
    use super::super::turn_failover::process_message_with_server_failover as run;

    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider = RecordingProvider {
        // Bound the resumed campaign with two tool-free follow-ups.
        tool_free_calls: &[1, 2, 3, 4, 5],
        ..Default::default()
    };
    let parent = Agent::new_with_initial_working_dir(
        provider.fork(),
        crate::tool::Registry::empty(),
        sandbox.root().to_str(),
    );
    let parent = Arc::new(tokio::sync::Mutex::new(parent));
    // Hold the parent lock so the terminal split uses the persisted snapshot.
    let busy = parent.lock().await;
    busy.session_for_split().clone().save_prepared().unwrap();
    let parent_id = busy.session_id();
    initialize_remote_session(parent_id, true).unwrap();
    let mut todos = open_snapshot().todos;
    todos[0].status = "in_progress".into();
    todo::save_todos(parent_id, &todos).unwrap();

    let (tx, mut rx) = mpsc::unbounded_channel();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        handle_split(1, parent_id, &parent, &tx, None),
    )
    .await
    .expect("split must not wait on the parent turn");
    let child_id = match rx.try_recv().unwrap() {
        ServerEvent::SplitResponse { new_session_id, .. } => new_session_id,
        event => panic!("expected SplitResponse, got {event:?}"),
    };
    assert_ne!(child_id, parent_id);
    let child = Agent::new_with_session(
        provider.fork(),
        crate::tool::Registry::empty(),
        crate::session::Session::load(&child_id).unwrap(),
        None,
    );
    let child = Arc::new(tokio::sync::Mutex::new(child));
    for (question, calls) in [("What is a branch?", 1), ("How does a tag differ?", 2)] {
        initialize_remote_session(&child_id, true).unwrap();
        run(child.clone(), question, vec![], None, tx.clone(), false)
            .await
            .unwrap();
        assert_eq!(provider.calls.load(Ordering::SeqCst), calls);
        assert_eq!(todo::load_todos(&child_id).unwrap(), todos);
        assert_eq!(todo::load_todos(parent_id).unwrap(), todos);
    }

    let (poke, _) = execute(&mut *child.lock().await, "poke", &[])
        .await
        .unwrap();
    let prompt = poke["next_prompt"].as_str().unwrap();
    assert!(prompt.contains(&todos[0].content));
    run(child, prompt, vec![], None, tx, false).await.unwrap();
    // Two questions, the explicit /poke, then two daemon follow-ups.
    assert_eq!(provider.calls.load(Ordering::SeqCst), 5);
    assert_eq!(todo::load_todos(parent_id).unwrap(), todos);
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
async fn cyber_policy_budget_spans_todo_pokes_but_not_new_user_requests() {
    use super::super::turn_failover::process_locked_message_with_server_failover as run;
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider = RecordingProvider {
        policy_failures: &[2, 4, 5],
        ..Default::default()
    };
    let mut agent = Agent::new(Arc::new(provider.clone()), crate::tool::Registry::empty());
    initialize_remote_session(agent.session_id(), true).unwrap();
    todo::save_todos(agent.session_id(), &open_snapshot().todos).unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();

    // The user turn succeeds. Two normal todo pokes are flagged, with a
    // successful policy reminder between them. Only the first gets a nudge.
    let error = run(&mut agent, "start", vec![], None, tx.clone())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("flagged on call 4"), "{error}");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 4);
    todo::save_todos(agent.session_id(), &[]).unwrap();
    run(&mut agent, "next task", vec![], None, tx)
        .await
        .unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), 6);
}

#[tokio::test]
async fn cyber_policy_does_not_resend_visible_input_to_native_agent_loops() {
    use super::super::turn_failover::process_locked_message_with_server_failover as run;
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider = RecordingProvider {
        policy_failures: &[1],
        owns_agent_loop: true,
        ..Default::default()
    };
    let mut agent = Agent::new(Arc::new(provider.clone()), crate::tool::Registry::empty());
    initialize_remote_session(agent.session_id(), true).unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    let error = run(&mut agent, "start", vec![], None, tx)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("flagged on call 1"), "{error}");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cyber_policy_poke_yields_to_interrupts_and_no_replay_receipts() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider = RecordingProvider {
        policy_failures: &[1],
        ..Default::default()
    };
    let mut agent = Agent::new(Arc::new(provider), crate::tool::Registry::empty());
    initialize_remote_session(agent.session_id(), true).unwrap();
    let policy = agent.run_once_capture("start").await.unwrap_err();
    assert_eq!(agent.last_message_role(), Some(Role::User));
    let lease = agent.claim_server_turn().unwrap();
    agent.queue_soft_interrupt(
        "redirect".into(),
        vec![],
        false,
        jcode_agent_runtime::SoftInterruptSource::User,
    );
    assert!(!reserve_policy_poke(&agent, &lease, &policy).unwrap());
    agent.soft_interrupt_queue().lock().unwrap().clear();
    let unknown =
        anyhow::anyhow!("invalid_request (cyber_policy): hosted turn outcome unknown: tool");
    assert!(!reserve_policy_poke(&agent, &lease, &unknown).unwrap());
    assert!(reserve_policy_poke(&agent, &lease, &policy).unwrap());
    agent.request_graceful_shutdown();
    assert!(!reserve_policy_poke(&agent, &lease, &policy).unwrap());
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
async fn interrupted_stream_skips_auto_poke_only_for_that_turn() {
    use super::super::turn_failover::process_locked_message_with_server_failover;

    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
    crate::env::set_var("JCODE_HOME", home.path());
    crate::config::Config::invalidate_cache();
    let blocked = Arc::new(tokio::sync::Notify::new());
    let provider = RecordingProvider {
        block_first_stream: Some(blocked.clone()),
        ..Default::default()
    };
    let mut agent = Agent::new_with_initial_working_dir(
        Arc::new(provider.clone()),
        crate::tool::Registry::empty(),
        home.path().to_str(),
    );
    let session = agent.session_id().to_owned();
    *provider.progress_session.lock().unwrap() = Some(session.clone());
    todo::save_todos(&session, &open_snapshot().todos).unwrap();
    initialize_remote_session(&session, true).unwrap();
    let path = state_path(&session).unwrap();
    let shutdown = agent.graceful_shutdown_signal();
    let (tx, _rx) = mpsc::unbounded_channel();

    // Fire only after the provider stream is polled, with ActiveTurnGuard live.
    let turn =
        process_locked_message_with_server_failover(&mut agent, "start", vec![], None, tx.clone());
    let interrupt = async {
        blocked.notified().await;
        shutdown.fire();
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(turn, interrupt)
    })
    .await
    .expect("interrupted stream did not return");
    result.unwrap();
    assert!(
        !shutdown.is_set(),
        "the stream guard resets the shared flag"
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    let state = read_state(&path).unwrap();
    assert!(state.poke_enabled);
    assert_eq!(state.turns, 0);
    assert!(state.last_notice.unwrap().contains("turn was interrupted"));

    // No manual reset or /poke: a new lease can continue the same pending work.
    process_locked_message_with_server_failover(&mut agent, "resume", vec![], None, tx)
        .await
        .unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), UNCHANGED_TURNS);
    assert!(read_state(&path).unwrap().turns > 0);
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
