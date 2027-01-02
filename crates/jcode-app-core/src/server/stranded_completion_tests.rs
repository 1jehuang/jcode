use super::*;
use crate::message::{ContentBlock, Message, StreamEvent, ToolDefinition};
use crate::provider::EventStream;
use crate::server::SwarmEventType;
use crate::server::live_turn::{LiveTurnSwarmContext, spawn_tracked_live_turn};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use tokio::sync::Notify;

const COMPLETION: &str = "background completion after final drain bg-late";
const CLIENT_TMUX: &str = "stranded-completion-client-b";

struct TestHome {
    previous: Option<std::ffi::OsString>,
    _directory: tempfile::TempDir,
}

impl TestHome {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("JCODE_HOME");
        crate::env::set_var("JCODE_HOME", directory.path());
        std::fs::write(
            directory.path().join("config.toml"),
            "[features]\nmemory = false\n",
        )
        .unwrap();
        crate::config::invalidate_config_cache();
        Self {
            previous,
            _directory: directory,
        }
    }
}

impl Drop for TestHome {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(home) => crate::env::set_var("JCODE_HOME", home),
            None => crate::env::remove_var("JCODE_HOME"),
        }
        crate::config::invalidate_config_cache();
    }
}

#[derive(Clone, Default)]
struct ControlledProvider {
    calls: Arc<AtomicUsize>,
    started: Arc<Notify>,
    release: Arc<Notify>,
    identities: Arc<std::sync::Mutex<Vec<Option<std::ffi::OsString>>>>,
}

#[async_trait::async_trait]
impl Provider for ControlledProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        anyhow::ensure!(call < 2, "completion must not start repeated model turns");
        let mut command = std::process::Command::new("unused-test-command");
        crate::hooks::apply_current_client_terminal_env(&mut command);
        let identity = command
            .get_envs()
            .find(|(key, _)| *key == "TMUX")
            .and_then(|(_, value)| value.map(std::ffi::OsStr::to_os_string));
        self.identities.lock().unwrap().push(identity);
        if call == 0 {
            self.started.notify_one();
            self.release.notified().await;
        }
        Ok(Box::pin(futures::stream::iter([
            Ok(StreamEvent::TextDelta(format!("response {call}"))),
            Ok(StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".into()),
            }),
        ])))
    }

    fn name(&self) -> &str {
        "test"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

struct Fixture {
    id: String,
    agent: Arc<Mutex<Agent>>,
    queue: jcode_agent_runtime::SoftInterruptQueue,
    provider: ControlledProvider,
    swarm: LiveTurnSwarmContext,
    _events: mpsc::UnboundedReceiver<ServerEvent>,
}

impl Fixture {
    async fn new() -> Self {
        let provider = ControlledProvider::default();
        let backend: Arc<dyn Provider> = Arc::new(provider.clone());
        let registry = Registry::new(Arc::clone(&backend)).await;
        registry.set_client_terminal_env(vec![("TMUX".into(), CLIENT_TMUX.into())]);
        let agent = Arc::new(Mutex::new(Agent::new(backend, registry)));
        let id = agent.lock().await.session_id().to_owned();
        let queue = agent.lock().await.soft_interrupt_queue();
        let (event_tx, events) = mpsc::unbounded_channel();
        let now = Instant::now();
        let members = Arc::new(RwLock::new(HashMap::from([(
            id.clone(),
            SwarmMember {
                session_id: id.clone(),
                event_tx,
                event_txs: HashMap::new(),
                working_dir: None,
                swarm_id: Some("completion-swarm".into()),
                swarm_enabled: true,
                status: "ready".into(),
                detail: None,
                task_label: None,
                friendly_name: None,
                report_back_to_session_id: None,
                latest_completion_report: None,
                role: "agent".into(),
                joined_at: now,
                last_status_change: now,
                is_headless: false,
                output_tail: None,
                todo_progress: None,
                todo_items: Vec::new(),
                runtime: Default::default(),
            },
        )])));
        let swarms_by_id = Arc::new(RwLock::new(HashMap::from([(
            "completion-swarm".into(),
            HashSet::from([id.clone()]),
        )])));
        let history = Arc::new(RwLock::new(VecDeque::new()));
        let counter = Arc::new(AtomicU64::new(0));
        let (event_tx, _) = broadcast::channel(16);
        let swarm =
            LiveTurnSwarmContext::new(&members, &swarms_by_id, &history, &counter, &event_tx);
        Self {
            id,
            agent,
            queue,
            provider,
            swarm,
            _events: events,
        }
    }

    fn status_refs(&self) -> SwarmStatusRefs<'_> {
        SwarmStatusRefs {
            members: &self.swarm.members,
            swarms_by_id: &self.swarm.swarms_by_id,
            event_history: &self.swarm.event_history,
            event_counter: &self.swarm.event_counter,
            event_tx: &self.swarm.event_tx,
        }
    }

    fn queue_completion(&self) {
        self.queue
            .lock()
            .unwrap()
            .push(jcode_agent_runtime::SoftInterruptMessage {
                content: COMPLETION.into(),
                images: Vec::new(),
                urgent: false,
                source: jcode_agent_runtime::SoftInterruptSource::BackgroundTask,
                client_id: None,
            });
    }

    fn task(&self, wake: bool) -> crate::bus::BackgroundTaskCompleted {
        crate::bus::BackgroundTaskCompleted {
            task_id: "late-completion".into(),
            tool_name: "bash".into(),
            display_name: None,
            session_id: self.id.clone(),
            status: crate::bus::BackgroundTaskStatus::Completed,
            exit_code: Some(0),
            output_preview: COMPLETION.into(),
            output_file: "unused.output".into(),
            duration_secs: 1.0,
            notify: false,
            wake,
        }
    }

    async fn dispatch(
        &self,
        task: &crate::bus::BackgroundTaskCompleted,
        sessions: &SessionAgents,
        queues: &SessionInterruptQueues,
    ) {
        super::super::background_tasks::dispatch_background_task_completion(
            task,
            sessions,
            queues,
            &self.swarm.members,
            &self.swarm.swarms_by_id,
            &self.swarm.event_history,
            &self.swarm.event_counter,
            &self.swarm.event_tx,
        )
        .await;
    }

    async fn assert_single_delivery(&self) {
        self.provider.release.notify_one();
        tokio::time::timeout(Duration::from_secs(5), self.provider.started.notified())
            .await
            .unwrap();
        let agent = tokio::time::timeout(Duration::from_secs(5), self.agent.lock())
            .await
            .unwrap();
        assert_eq!(self.provider.calls.load(Ordering::SeqCst), 1);
        assert_eq!(agent.messages().iter().flat_map(|message| message.content.iter())
            .filter(|block| matches!(block, ContentBlock::Text { text, .. } if text.contains(COMPLETION))).count(), 1);
        assert!(self.queue.lock().unwrap().is_empty());
        assert_eq!(
            *self.provider.identities.lock().unwrap(),
            vec![Some(CLIENT_TMUX.into())]
        );
    }

    async fn assert_followup(&self) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.provider.calls.load(Ordering::SeqCst) < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("late completion must start a follow-up without another user message");
        let agent = tokio::time::timeout(Duration::from_secs(5), self.agent.lock())
            .await
            .unwrap();
        assert_eq!(self.provider.calls.load(Ordering::SeqCst), 2);
        let deliveries = agent.messages().iter().flat_map(|message| message.content.iter())
            .filter(|block| matches!(block, ContentBlock::Text { text, .. } if text.contains(COMPLETION))).count();
        assert_eq!(deliveries, 1, "completion enters model history once");
        assert!(self.queue.lock().unwrap().is_empty());
        assert_eq!(
            *self.provider.identities.lock().unwrap(),
            vec![Some(CLIENT_TMUX.into()), Some(CLIENT_TMUX.into())],
            "the follow-up must keep the accepting client's terminal identity",
        );
    }
}

#[test]
fn completion_release_retries_after_a_catalog_reader_releases_agent() {
    let _guard = crate::storage::lock_test_env();
    let _home = TestHome::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let fixture = Fixture::new().await;
            fixture.queue_completion();
            let reader = fixture.agent.lock().await;
            let (released, observed) = tokio::sync::oneshot::channel();
            super::super::live_turn::spawn_pending_runtime_messages_after_release(
                async move { released.send(()).unwrap() },
                fixture.id.clone(),
                fixture.agent.clone(),
                fixture.swarm.clone(),
            );
            observed.await.unwrap();
            assert_eq!(fixture.queue.lock().unwrap().len(), 1);
            assert_eq!(fixture.provider.calls.load(Ordering::SeqCst), 0);
            drop(reader);
            fixture.assert_single_delivery().await;
        });
}

#[test]
fn delayed_completion_revalidates_status_and_turn_ownership() {
    let _guard = crate::storage::lock_test_env();
    let _home = TestHome::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for paused in [true, false] {
                let fixture = Fixture::new().await;
                fixture.queue_completion();
                let reader = fixture.agent.lock().await;
                let mut retry = Box::pin(
                    super::super::background_tasks::run_pending_runtime_messages(
                        &fixture.id,
                        fixture.agent.clone(),
                        fixture.swarm.clone(),
                    ),
                );
                assert!(futures::poll!(&mut retry).is_pending());
                let mut initial = Box::pin(
                    super::super::background_tasks::try_run_pending_runtime_messages(
                        &fixture.id,
                        fixture.agent.clone(),
                        fixture.swarm.clone(),
                    ),
                );
                assert!(futures::poll!(&mut initial).is_ready());
                let owner = if paused {
                    fixture
                        .swarm
                        .members
                        .write()
                        .await
                        .get_mut(&fixture.id)
                        .unwrap()
                        .status = "paused".into();
                    None
                } else {
                    Some(reader.claim_server_turn().unwrap())
                };
                drop(reader);
                retry.await;
                assert_eq!(fixture.queue.lock().unwrap().len(), 1);
                assert_eq!(fixture.provider.calls.load(Ordering::SeqCst), 0);
                drop(owner);
            }
        });
}

#[test]
fn completion_queue_admission_retries_after_the_agent_becomes_idle() {
    let _guard = crate::storage::lock_test_env();
    let _home = TestHome::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let fixture = Fixture::new().await;
            let sessions = Arc::new(super::super::session_manager::SessionManager::from_agents(
                HashMap::from([(fixture.id.clone(), fixture.agent.clone())]),
            ));
            let queues = Arc::new(RwLock::new(HashMap::from([(
                fixture.id.clone(),
                fixture.queue.clone(),
            )])));
            let agent = fixture.agent.lock().await;
            let queue_lookup = queues.write().await;
            let task = fixture.task(true);
            let mut dispatch = Box::pin(fixture.dispatch(&task, &sessions, &queues));
            // Poll the real dispatcher through its idle attempt to the blocked queue lookup.
            assert!(futures::poll!(&mut dispatch).is_pending());
            drop(agent);
            drop(queue_lookup);
            dispatch.await;
            fixture.assert_single_delivery().await;
        });
}

#[test]
fn automatic_completions_keep_quiet_detached_and_migrated_sessions_queued() {
    let _guard = crate::storage::lock_test_env();
    let _home = TestHome::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for state in [
                "stopped",
                "completed",
                "done",
                "suspended",
                "paused",
                "detached",
                "moved",
                "stale",
            ] {
                let mut fixture = Fixture::new().await;
                if state == "detached" {
                    fixture._events.close();
                    let mut members = fixture.swarm.members.write().await;
                    let member = members.get_mut(&fixture.id).unwrap();
                    member
                        .event_txs
                        .insert("closed-client".into(), member.event_tx.clone());
                } else if matches!(state, "moved" | "stale") {
                    crate::storage::write_session_lease(&crate::storage::SessionLease {
                        session_id: fixture.id.clone(),
                        epoch: 1,
                        away_host: (state == "moved").then(|| "other-machine".into()),
                        repo_root: None,
                        last_sync_snapshot: None,
                        last_sync_head: None,
                        updated_at: "now".into(),
                    })
                    .unwrap();
                    assert!(fixture.agent.lock().await.session_lease_blocked());
                } else {
                    fixture
                        .swarm
                        .members
                        .write()
                        .await
                        .get_mut(&fixture.id)
                        .unwrap()
                        .status = state.into();
                }
                fixture.queue_completion();
                super::super::background_tasks::run_pending_runtime_messages(
                    &fixture.id,
                    fixture.agent.clone(),
                    fixture.swarm.clone(),
                )
                .await;
                assert_eq!(fixture.queue.lock().unwrap().len(), 1, "{state}");
                assert_eq!(fixture.provider.calls.load(Ordering::SeqCst), 0, "{state}");
            }
        });
}

#[test]
fn rejected_runtime_admission_restores_the_entire_queued_envelope_in_order() {
    let _guard = crate::storage::lock_test_env();
    let _home = TestHome::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let fixture = Fixture::new().await;
            for (source, content) in [
                (jcode_agent_runtime::SoftInterruptSource::User, "user-first"),
                (
                    jcode_agent_runtime::SoftInterruptSource::BackgroundTask,
                    COMPLETION,
                ),
            ] {
                fixture
                    .queue
                    .lock()
                    .unwrap()
                    .push(jcode_agent_runtime::SoftInterruptMessage {
                        content: content.into(),
                        images: vec![("image/png".into(), "test-image".into())],
                        urgent: true,
                        source,
                        client_id: Some("caller-token".into()),
                    });
            }
            let expected = format!("{:?}", fixture.queue.lock().unwrap());
            let fence = crate::runtime_activity::global()
                .try_idle_sessions(&std::collections::BTreeSet::from([fixture.id.clone()]))
                .unwrap();
            super::super::background_tasks::run_pending_runtime_messages(
                &fixture.id,
                fixture.agent.clone(),
                fixture.swarm.clone(),
            )
            .await;
            assert_eq!(format!("{:?}", fixture.queue.lock().unwrap()), expected);
            assert_eq!(fixture.provider.calls.load(Ordering::SeqCst), 0);
            drop(fence);
        });
}

#[test]
fn external_wake_and_opt_out_never_start_automatic_model_work() {
    let _guard = crate::storage::lock_test_env();
    let home = TestHome::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for external in [false, true] {
                std::fs::write(
                    home._directory.path().join("config.toml"),
                    format!(
                        "[features]\nmemory = false\n[server]\nwake_mode = \"{}\"\n",
                        if external { "external" } else { "internal" }
                    ),
                )
                .unwrap();
                crate::config::invalidate_config_cache();
                let fixture = Fixture::new().await;
                let sessions =
                    Arc::new(super::super::session_manager::SessionManager::from_agents(
                        HashMap::from([(fixture.id.clone(), fixture.agent.clone())]),
                    ));
                let queues = Arc::new(RwLock::new(HashMap::from([(
                    fixture.id.clone(),
                    fixture.queue.clone(),
                )])));
                fixture
                    .dispatch(&fixture.task(external), &sessions, &queues)
                    .await;
                assert!(fixture.queue.lock().unwrap().is_empty());
                if external {
                    fixture.queue_completion();
                    super::super::background_tasks::run_pending_runtime_messages(
                        &fixture.id,
                        fixture.agent.clone(),
                        fixture.swarm.clone(),
                    )
                    .await;
                    assert_eq!(fixture.queue.lock().unwrap().len(), 1);
                }
                assert_eq!(fixture.provider.calls.load(Ordering::SeqCst), 0);
            }
        });
}

#[test]
fn client_completion_after_final_drain_runs_after_publication_pin() {
    let _guard = crate::storage::lock_test_env();
    let _home = TestHome::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let fixture = Fixture::new().await;
            let (tx, _rx) = mpsc::unbounded_channel();
            let (done_tx, mut done_rx) = mpsc::unbounded_channel();
            let mut processing = false;
            let mut message_id = None;
            let mut session_id = None;
            let mut task = None;
            let sessions = Arc::new(super::super::session_manager::SessionManager::from_agents(
                HashMap::from([(fixture.id.clone(), fixture.agent.clone())]),
            ));
            crate::hooks::with_client_terminal_env(
                vec![("TMUX".into(), "stranded-completion-daemon-a".into())],
                start_processing_message(
                    &sessions,
                    None,
                    ProcessingMessage {
                        inline_html: false,
                        jarvis_voice: false,
                        id: 7,
                        content: "primary turn".into(),
                        images: Vec::new(),
                        system_reminder: None,
                        active_skill: None,
                        pending_check: None,
                        server_failover: false,
                    },
                    &fixture.id,
                    &mut ProcessingState {
                        client_is_processing: &mut processing,
                        message_id: &mut message_id,
                        session_id: &mut session_id,
                        task: &mut task,
                    },
                    &fixture.agent,
                    &tx,
                    &done_tx,
                    vec![("TMUX".into(), CLIENT_TMUX.into())],
                    &fixture.status_refs(),
                ),
            )
            .await;
            fixture.provider.release.notify_one();
            let (_, result, report, _, pin) =
                tokio::time::timeout(Duration::from_secs(5), done_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
            task.take().expect("actual client task").await.unwrap();
            assert!(result.is_ok(), "{result:?}");
            let pin = pin.expect("actor retains the publication reservation");
            record_processing_completion(Some(&fixture.id), result, report, &fixture.status_refs())
                .await;
            assert!(fixture.agent.lock().await.claim_server_turn().is_err());
            fixture.queue_completion();
            assert_eq!(fixture.provider.calls.load(Ordering::SeqCst), 1);
            drop(pin);
            fixture.assert_followup().await;
        });
}

#[test]
fn server_completion_after_final_drain_starts_followup() {
    let _guard = crate::storage::lock_test_env();
    let _home = TestHome::new();
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        let fixture = Fixture::new().await;
        let mut events = fixture.swarm.event_tx.subscribe();
        assert!(crate::hooks::with_client_terminal_env(
            vec![("TMUX".into(), CLIENT_TMUX.into())],
            spawn_tracked_live_turn(
            &fixture.id, Arc::clone(&fixture.agent).lock_owned().await,
            "primary turn".into(), None, None, None, fixture.swarm.clone(),
            ),
        ).await);
        fixture.provider.started.notified().await;
        // The ready event is emitted after model completion and before the
        // status broadcast reads this map, so this is a real last-drain barrier.
        let gate = fixture.swarm.swarms_by_id.write().await;
        fixture.provider.release.notify_one();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let event = events.recv().await.unwrap();
                if matches!(event.event, SwarmEventType::StatusChange { new_status, .. } if new_status == "ready") { break; }
            }
        }).await.unwrap();
        fixture.queue_completion();
        drop(gate);
        fixture.assert_followup().await;
    });
}
