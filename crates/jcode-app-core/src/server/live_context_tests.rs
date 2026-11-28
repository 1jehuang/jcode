#![cfg_attr(test, allow(clippy::await_holding_lock))]
use super::*;
use crate::bus::BackgroundTaskStalled;
use crate::message::{Message, StreamEvent, ToolDefinition};
use crate::provider::{EventStream, Provider};
use crate::tool::Registry;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::mpsc;

struct WakeProvider;

#[async_trait::async_trait]
impl Provider for WakeProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<EventStream> {
        Ok(Box::pin(futures::stream::iter(vec![
            Ok(StreamEvent::TextDelta("done".into())),
            Ok(StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".into()),
            }),
        ])))
    }
    fn name(&self) -> &str {
        "mock"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self)
    }
}

struct WakeSandbox {
    _mode: jcode_env::EnvVarGuard,
    _provider: jcode_env::EnvVarGuard,
    _home: crate::auth::test_sandbox::AuthTestSandbox,
}

impl Drop for WakeSandbox {
    fn drop(&mut self) {
        crate::config::Config::invalidate_cache();
    }
}

fn wake_sandbox() -> WakeSandbox {
    let home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let sandbox = WakeSandbox {
        _mode: jcode_env::EnvVarGuard::set("JCODE_WAKE_MODE", "internal"),
        // The fake relay never acquires a desktop submission permit.
        _provider: jcode_env::EnvVarGuard::remove(
            crate::serverless_client::SERVERLESS_PROVIDER_ENV,
        ),
        _home: home,
    };
    crate::config::Config::invalidate_cache();
    sandbox
}

struct LiveContext {
    sid: String,
    agent: Arc<Mutex<Agent>>,
    sessions: SessionAgents,
    queues: super::super::SessionInterruptQueues,
    swarm: LiveTurnSwarmContext,
    rx: mpsc::UnboundedReceiver<ServerEvent>,
}

async fn live_context(provider: Arc<dyn Provider>) -> LiveContext {
    let mut agent = Agent::new(provider, Registry::empty());
    agent.set_memory_enabled(false);
    let sid = agent.session_id().to_string();
    let queue = agent.soft_interrupt_queue();
    let agent = Arc::new(Mutex::new(agent));
    let sessions = Arc::new(super::super::session_manager::SessionManager::new());
    sessions
        .register_new(sid.clone(), agent.clone())
        .await
        .unwrap();
    let queues = Arc::new(RwLock::new(HashMap::from([(sid.clone(), queue)])));
    let (tx, rx) = mpsc::unbounded_channel();
    let member = SwarmMember {
        session_id: sid.clone(),
        event_tx: tx,
        event_txs: HashMap::new(),
        working_dir: None,
        swarm_id: None,
        swarm_enabled: true,
        status: "ready".into(),
        detail: None,
        task_label: None,
        friendly_name: None,
        report_back_to_session_id: None,
        latest_completion_report: None,
        role: "agent".into(),
        joined_at: std::time::Instant::now(),
        last_status_change: std::time::Instant::now(),
        is_headless: true,
        output_tail: None,
        todo_progress: None,
        todo_items: vec![],
        runtime: Default::default(),
    };
    let members = Arc::new(RwLock::new(HashMap::from([(sid.clone(), member)])));
    let swarms = Arc::new(RwLock::new(HashMap::new()));
    let history = Arc::new(RwLock::new(VecDeque::new()));
    let counter = Arc::new(AtomicU64::new(0));
    let (swarm_tx, _) = broadcast::channel(16);
    LiveContext {
        sid,
        agent,
        sessions,
        queues,
        swarm: LiveTurnSwarmContext::new(&members, &swarms, &history, &counter, &swarm_tx),
        rx,
    }
}

/// The producer's `notify` preference controls receipt cards, not whether an
/// actual model injection gets its own chronological transcript entry.
#[tokio::test]
async fn silent_stall_and_await_wakes_publish_idle_and_queued_context_entries() {
    let _sandbox = wake_sandbox();
    let LiveContext {
        sid,
        agent,
        sessions,
        queues,
        swarm,
        mut rx,
    } = live_context(Arc::new(WakeProvider)).await;
    let LiveTurnSwarmContext {
        members,
        swarms_by_id: swarms,
        event_history: history,
        event_counter: counter,
        event_tx: swarm_tx,
        ..
    } = swarm;

    for queued in [false, true] {
        for await_result in [false, true] {
            let busy = if queued {
                Some(agent.lock().await)
            } else {
                None
            };
            let expected = if await_result {
                let event = crate::bus::SwarmAwaitCompleted {
                    session_id: sid.clone(),
                    completed: true,
                    summary: "workers done".into(),
                    notification: "Await resolved: workers done".into(),
                    notify: false,
                    wake: true,
                };
                super::super::background_tasks::dispatch_swarm_await_completion(
                    &event, &sessions, &queues, &members, &swarms, &history, &counter, &swarm_tx,
                )
                .await;
                event.notification
            } else {
                let event = crate::bus::BackgroundTaskStalled {
                    elapsed_review: false,
                    task_id: "quiet-task".into(),
                    tool_name: "bash".into(),
                    display_name: None,
                    session_id: sid.clone(),
                    stall_wake_seconds: 30,
                    running_secs: 60.0,
                    output_tail: "still working".into(),
                    output_file: "quiet.output".into(),
                    notify: false,
                    wake: true,
                };
                let expected = crate::message::format_background_task_stalled_markdown(&event);
                super::super::background_tasks::dispatch_background_task_stalled(
                    &event, &sessions, &queues, &members, &swarms, &history, &counter, &swarm_tx,
                )
                .await;
                expected
            };
            drop(busy);
            if queued {
                assert_eq!(agent.lock().await.soft_interrupt_count(), 1);
                let (turn_tx, mut turn_rx) = mpsc::unbounded_channel();
                agent
                    .lock()
                    .await
                    .run_once_streaming_mpsc("continue", vec![], None, turn_tx)
                    .await
                    .unwrap();
                let mut delivered = 0;
                while let Ok(event) = turn_rx.try_recv() {
                    if let ServerEvent::SoftInterruptInjected { content, .. } = event {
                        assert_eq!(content, expected);
                        delivered += 1;
                    }
                }
                assert_eq!(delivered, 1, "queued delivery must create one entry");
            } else {
                let mut delivered = 0;
                tokio::time::timeout(std::time::Duration::from_secs(10), async {
                    loop {
                        let event = rx.recv().await.unwrap();
                        let event = match event {
                            ServerEvent::TurnEvent { event, .. } => *event,
                            event => event,
                        };
                        match event {
                            ServerEvent::SoftInterruptInjected { content, .. }
                                if content == expected =>
                            {
                                delivered += 1
                            }
                            ServerEvent::Notification { .. } => {
                                panic!("notify=false must not add a receipt card")
                            }
                            ServerEvent::Error { message, .. } => panic!("wake failed: {message}"),
                            ServerEvent::Done { .. } => break,
                            _ => {}
                        }
                    }
                })
                .await
                .unwrap();
                assert_eq!(delivered, 1, "idle wake input must create one entry");
                // Join the reservation before the next dispatch.
                drop(agent.lock().await);
            }
        }
    }

    // The watchdog deliberately only queues its worker nudge. The owner's
    // separate warning card is not a substitute for the worker's delivery.
    let nudge = super::super::swarm_watchdog::nudge_message(600);
    assert!(
        super::super::queue_soft_interrupt_for_session(
            &sid,
            nudge.clone(),
            false,
            jcode_agent_runtime::SoftInterruptSource::System,
            &queues,
            &sessions,
        )
        .await
    );
    let (tx, mut events) = mpsc::unbounded_channel();
    agent
        .lock()
        .await
        .run_once_streaming_mpsc("continue", vec![], None, tx)
        .await
        .unwrap();
    let delivered = std::iter::from_fn(|| events.try_recv().ok())
        .filter(|event| {
            matches!(event, ServerEvent::SoftInterruptInjected {
            content, display_role, ..
        } if content == &nudge && display_role.as_deref() == Some("system"))
        })
        .count();
    assert_eq!(delivered, 1);
    let stored = crate::session::Session::load(&sid).unwrap();
    assert!(stored.messages.iter().any(|message| {
        message.display_role == Some(crate::session::StoredDisplayRole::System)
            && message.content.iter().any(|block| {
                matches!(block,
                crate::message::ContentBlock::Text { text, .. } if text == &nudge)
            })
    }));
}

const LOGIN_REJECTION: &str = concat!(
    "turn failed (409 Conflict): turn execution or persistence failed: ",
    "The provider rejected this login and Jcode could not refresh it. ",
    "Sign in again with /login, or choose another account with /model."
);
const CONTINUITY_FENCE: &str = "hosted turn outcome unknown: could not confirm original turn";

#[test]
fn elapsed_review_requires_the_exact_gateway_login_rejection() {
    assert!(hosted_login_denied(&anyhow::anyhow!(LOGIN_REJECTION)));
    assert!(hosted_login_denied(
        &anyhow::anyhow!(LOGIN_REJECTION).context(CONTINUITY_FENCE)
    ));
    for other in [
        anyhow::anyhow!(LOGIN_REJECTION.replace("409 Conflict", "502 Bad Gateway")),
        anyhow::anyhow!("quoted: {LOGIN_REJECTION}"),
        anyhow::anyhow!("{LOGIN_REJECTION} (retry_after_secs=60)"),
        anyhow::anyhow!("{CONTINUITY_FENCE}: {LOGIN_REJECTION}"),
        anyhow::anyhow!(LOGIN_REJECTION).context("hosted turn outcome unknown: stream interrupted"),
        anyhow::anyhow!(LOGIN_REJECTION)
            .context("unrelated cause")
            .context(CONTINUITY_FENCE),
    ] {
        assert!(!hosted_login_denied(&other), "{other:#}");
    }
}

#[derive(Clone)]
struct ReviewProvider {
    name: &'static str,
    failure: fn() -> anyhow::Error,
    calls: Arc<AtomicU64>,
}

impl ReviewProvider {
    fn new(name: &'static str, failure: fn() -> anyhow::Error) -> Arc<Self> {
        Arc::new(Self {
            name,
            failure,
            calls: Arc::default(),
        })
    }
}

#[async_trait::async_trait]
impl Provider for ReviewProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<EventStream> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        // Like the native relay, deliver the gateway result through the stream.
        Ok(Box::pin(futures::stream::iter([Err((self.failure)())])))
    }

    fn name(&self) -> &str {
        self.name
    }

    fn owns_agent_loop(&self) -> bool {
        self.name == "serverless"
    }

    fn relays_remote_agent_activity(&self) -> bool {
        self.owns_agent_loop()
    }

    fn set_model(&self, _: &str) -> anyhow::Result<()> {
        Ok(())
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

impl LiveContext {
    fn elapsed_review(&self) -> BackgroundTaskStalled {
        BackgroundTaskStalled {
            elapsed_review: true,
            task_id: "review-task".into(),
            tool_name: "bash".into(),
            display_name: None,
            session_id: self.sid.clone(),
            stall_wake_seconds: 300,
            running_secs: 300.0,
            output_tail: "working".into(),
            output_file: "test.output".into(),
            notify: true,
            wake: true,
        }
    }

    async fn dispatch_stall(&mut self, task: &BackgroundTaskStalled) -> Option<String> {
        let observer = self.sessions.turn_observer(&self.sid).unwrap();
        let before = observer.latest_turn_id();
        super::super::background_tasks::dispatch_background_task_stalled(
            task,
            &self.sessions,
            &self.queues,
            &self.swarm.members,
            &self.swarm.swarms_by_id,
            &self.swarm.event_history,
            &self.swarm.event_counter,
            &self.swarm.event_tx,
        )
        .await;
        // The reservation is claimed synchronously and covers the event drain.
        // Waiting for Error alone could race the next dispatch with publication.
        tokio::time::timeout(Duration::from_secs(10), async {
            while observer.active().is_some() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("review turn must finish");
        let mut error = None;
        let mut notifications = 0;
        while let Ok(event) = self.rx.try_recv() {
            let event = match event {
                ServerEvent::TurnEvent { event, .. } => *event,
                event => event,
            };
            match event {
                ServerEvent::Notification {
                    from_session,
                    message,
                    ..
                } if from_session == "background_task" => {
                    assert_eq!(
                        message,
                        crate::message::format_background_task_stalled_markdown(task)
                    );
                    notifications += 1;
                }
                ServerEvent::Error { id: 0, message, .. } => {
                    assert!(error.replace(message).is_none())
                }
                ServerEvent::Done { .. } => panic!("unexpected successful review"),
                _ => {}
            }
        }
        assert_eq!(notifications, usize::from(task.notify));
        assert_eq!(
            observer.latest_turn_id(),
            before + u64::from(error.is_some())
        );
        assert_eq!(self.agent.lock().await.soft_interrupt_count(), 0);
        error
    }
}

#[tokio::test]
async fn denied_review_notifies_without_resubmitting_or_queuing_the_same_task() {
    let _sandbox = wake_sandbox();
    let provider = ReviewProvider::new("serverless", || {
        anyhow::anyhow!(LOGIN_REJECTION).context(CONTINUITY_FENCE)
    });
    let mut live = live_context(provider.clone()).await;
    let mut task = live.elapsed_review();
    let error = live.dispatch_stall(&task).await.unwrap();
    assert_eq!(error, format!("{CONTINUITY_FENCE}: {LOGIN_REJECTION}"));
    assert!(crate::network_retry::hosted_turn_stop(&error).is_some());
    let messages = live.agent.lock().await.message_count();
    for hour in 1..=3 {
        task.running_secs += 3600.0;
        task.output_tail = format!("still working at hour {hour}");
        assert!(live.dispatch_stall(&task).await.is_none());
        assert_eq!(live.agent.lock().await.message_count(), messages);
    }
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(live.swarm.members.read().await[&live.sid].status, "failed");

    // Even identical text is an ordinary submission without typed provenance.
    let (tx, _rx) = mpsc::unbounded_channel();
    let text = crate::message::format_background_task_stalled_markdown(&task);
    let error = live
        .agent
        .lock()
        .await
        .run_once_streaming_mpsc(&text, vec![], None, tx)
        .await
        .unwrap_err();
    assert!(hosted_login_denied(&error));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert!(live.dispatch_stall(&task).await.is_some());

    task.task_id = "other-task".into();
    assert!(live.dispatch_stall(&task).await.is_some());
    task.elapsed_review = false;
    task.stall_wake_seconds = 30;
    assert!(live.dispatch_stall(&task).await.is_some());
    assert!(!live.agent.lock().await.elapsed_review_denied(&task.task_id));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 5);
}

#[tokio::test]
async fn local_or_nonterminal_reviews_and_login_during_submission_keep_waking() {
    let _sandbox = wake_sandbox();
    for provider in [
        ReviewProvider::new("mock", || anyhow::anyhow!(LOGIN_REJECTION)),
        ReviewProvider::new("serverless", || {
            anyhow::anyhow!(
                "turn failed (409 Conflict): turn execution or persistence failed: selected serverless account is cooling down"
            )
        }),
        ReviewProvider::new("serverless", || {
            crate::auth::bump_auth_status_generation_for_tests();
            anyhow::anyhow!(LOGIN_REJECTION)
        }),
    ] {
        let mut live = live_context(provider.clone()).await;
        let mut task = live.elapsed_review();
        task.notify = false;
        for _ in 0..2 {
            assert!(live.dispatch_stall(&task).await.is_some());
        }
        assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    }
}

#[tokio::test]
async fn review_receipt_expires_without_sliding_and_yields_to_auth_selection_and_input() {
    let _sandbox = wake_sandbox();
    let provider = ReviewProvider::new("serverless", || anyhow::anyhow!(LOGIN_REJECTION));
    let mut live = live_context(provider).await;
    let task = live.elapsed_review();
    assert!(live.dispatch_stall(&task).await.is_some());
    crate::auth::bump_auth_status_generation_for_tests();
    assert!(live.dispatch_stall(&task).await.is_some());
    live.agent.lock().await.set_model("another-model").unwrap();
    assert!(live.dispatch_stall(&task).await.is_some());
    live.agent
        .lock()
        .await
        .append_user_context_message("new input", vec![])
        .unwrap();
    assert!(live.dispatch_stall(&task).await.is_some());

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(23 * 3600)).await;
    tokio::time::resume();
    assert!(live.dispatch_stall(&task).await.is_none());
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3600)).await;
    tokio::time::resume();
    assert!(live.dispatch_stall(&task).await.is_some());

    let mut agent = live.agent.lock().await;
    assert!(agent.elapsed_review_denied(&task.task_id));
    agent.push_alert("new alert".into());
    assert!(!agent.elapsed_review_denied(&task.task_id));
    assert_eq!(agent.take_alerts(), ["new alert"]);
    agent.queue_soft_interrupt(
        "queued input".into(),
        vec![],
        false,
        crate::agent::SoftInterruptSource::User,
    );
    assert!(!agent.elapsed_review_denied(&task.task_id));
    assert_eq!(agent.soft_interrupt_count(), 1);
}
