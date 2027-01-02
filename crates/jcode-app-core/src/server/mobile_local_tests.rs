//! Phone messages entering sessions held by this daemon.

use super::super::live_turn::LiveTurnSwarmContext;
use super::super::mobile_local::DaemonSessions;
use super::*;
use crate::mobile_runner::{LiveSession, LocalSessionHost};

#[path = "mobile_actions_tests.rs"]
mod actions;

#[path = "mobile_hosted_tests.rs"]
mod hosted;

#[path = "mobile_quota_tests.rs"]
mod quota;

struct Fixture<P = StreamingMockProvider> {
    host: DaemonSessions,
    agent: Arc<Mutex<Agent>>,
    session_id: String,
    events: mpsc::UnboundedReceiver<ServerEvent>,
    provider: Arc<P>,
}

async fn fixture() -> Fixture {
    fixture_with(Arc::new(StreamingMockProvider::default())).await
}

async fn fixture_with<P: Provider + 'static>(provider: Arc<P>) -> Fixture<P> {
    let agent = test_agent(provider.fork_for_new_session()).await;
    fixture_for_agent(provider, agent).await
}

async fn fixture_for_agent<P: Provider + 'static>(
    provider: Arc<P>,
    agent: Arc<Mutex<Agent>>,
) -> Fixture<P> {
    let session_id = agent.lock().await.session_id().to_string();
    let sessions = Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::from([(session_id.clone(), agent.clone())]),
    ));
    let (tx, events) = mpsc::unbounded_channel();
    let mut member = attached_swarm_member(&session_id, tx.clone());
    member.event_txs.insert("window-1".to_string(), tx);
    let members = Arc::new(RwLock::new(HashMap::from([(session_id.clone(), member)])));
    let (swarms_by_id, event_history, event_counter, swarm_event_tx) = empty_swarm_status_state();
    let host = DaemonSessions {
        provider: provider.clone(),
        mcp_pool: Arc::new(tokio::sync::OnceCell::new()),
        sessions,
        soft_interrupt_queues: Arc::new(RwLock::new(HashMap::new())),
        swarm: LiveTurnSwarmContext::new(
            &members,
            &swarms_by_id,
            &event_history,
            &event_counter,
            &swarm_event_tx,
        ),
    };
    Fixture {
        host,
        agent,
        session_id,
        events,
        provider,
    }
}

/// Events up to and including the terminal `Done`.
async fn until_done(events: &mut mpsc::UnboundedReceiver<ServerEvent>) -> Vec<ServerEvent> {
    timeout(Duration::from_secs(5), async {
        let mut seen = Vec::new();
        loop {
            let event = unwrap_test_turn_event(events.recv().await.expect("member stream closed"));
            let done = matches!(event, ServerEvent::Done { .. });
            seen.push(event);
            if done {
                return seen;
            }
        }
    })
    .await
    .expect("turn should finish")
}

async fn transcript(agent: &Arc<Mutex<Agent>>) -> String {
    let agent = timeout(Duration::from_secs(5), agent.lock())
        .await
        .expect("turn should release the agent");
    format!("{:?}", agent.messages())
}

#[tokio::test]
async fn inline_html_from_phone_runs_once_then_disappears_on_the_same_agent() {
    let mut f = fixture().await;
    let html = "<button>XPS</button>".repeat(1200);
    f.provider.queue_response(vec![
        StreamEvent::ToolUseStart {
            id: "diagram".into(),
            name: "inline_html".into(),
        },
        StreamEvent::ToolInputDelta(serde_json::json!({"title":"XPS", "html":html}).to_string()),
        StreamEvent::ToolUseEnd,
        StreamEvent::MessageEnd {
            stop_reason: Some("tool_use".into()),
        },
    ]);
    for answer in ["shown", "ordinary"] {
        f.provider.queue_response(vec![
            StreamEvent::TextDelta(answer.into()),
            StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".into()),
            },
        ]);
    }
    f.host
        .deliver_prompt(&f.session_id, "diagram", vec![], true)
        .await
        .unwrap();
    until_done(&mut f.events).await;
    let saved = transcript(&f.agent).await;
    assert!(saved.contains(jcode_harness_api::inline_html::RECEIPT));
    assert!(saved.contains(&html));
    f.host.deliver(&f.session_id, "plain").await.unwrap();
    until_done(&mut f.events).await;
    assert_eq!(
        *f.provider.html_offers.lock().unwrap(),
        vec![true, true, false]
    );
}

#[tokio::test]
async fn idle_session_is_reported_live_and_a_phone_message_starts_a_turn() {
    let mut f = fixture().await;
    f.provider.queue_response(vec![
        StreamEvent::TextDelta("on it".to_string()),
        StreamEvent::MessageEnd { stop_reason: None },
    ]);
    assert_eq!(
        f.host.live_sessions().await,
        vec![LiveSession {
            session_id: f.session_id.clone(),
            busy: false
        }]
    );

    f.host
        .deliver(&f.session_id, "phone: run the tests")
        .await
        .unwrap();
    let events = until_done(&mut f.events).await;
    assert!(
        events.iter().any(|event| matches!(event,
            ServerEvent::PeerUserMessage { content, session_id: Some(owner) } if content == "phone: run the tests" && owner == &f.session_id)),
        "the session's own window must show the prompt: {events:?}"
    );
    let transcript = transcript(&f.agent).await;
    assert!(transcript.contains("phone: run the tests"), "{transcript}");
    assert!(transcript.contains("on it"), "{transcript}");
    let agent = f.agent.lock().await;
    let stored = agent
        .messages()
        .iter()
        .find(|message| {
            message.content.iter().any(|block| matches!(
            block,
            crate::message::ContentBlock::Text { text, .. } if text == "phone: run the tests"
        ))
        })
        .expect("persisted phone prompt");
    assert_eq!(stored.role, crate::message::Role::User);
    assert_eq!(
        stored.display_role, None,
        "phone prompts must sync as user, not system"
    );
}

#[tokio::test]
async fn busy_context_uses_this_sessions_provider_and_worktree_without_waiting() -> Result<()> {
    use crate::server::{SessionControlHandle, state::remove_background_tool_signal};
    let f = fixture().await;
    let root = tempfile::tempdir()?;
    let repo = root.path().join("worktree");
    let cwd = repo.join("crates/private-subdir");
    std::fs::create_dir_all(&cwd)?;
    std::fs::write(repo.join(".git"), "gitdir: /private/other/path")?;
    {
        let mut members = f.host.swarm.members.write().await;
        let member = members.get_mut(&f.session_id).unwrap();
        member.status = "running".into();
        member.working_dir = Some(cwd);
        member.runtime.provider = Some("serverless".into()); // stale
    }
    let busy = f.agent.lock().await;
    let _control = SessionControlHandle::new(
        &f.session_id,
        busy.soft_interrupt_queue(),
        busy.background_tool_signal(),
        busy.graceful_shutdown_signal(),
    )
    .with_provider(busy.provider_handle());
    let live = f.host.live_sessions().await;
    let contexts = timeout(Duration::from_secs(1), f.host.live_contexts(&live, "desk")).await?;
    remove_background_tool_signal(&f.session_id);
    assert_eq!(
        serde_json::to_value(&contexts[&f.session_id])?,
        serde_json::json!({"runtime":"local", "execution_machine":"desk", "repo":"worktree"})
    );
    drop(busy);
    Ok(())
}

#[tokio::test]
async fn mobile_session_info_and_heartbeat_share_busy_local_api_receipts() -> Result<()> {
    use crate::server::mobile_local::mobile_session_info;
    use jcode_provider_core::ServingAuth;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone, Default)]
    struct Api {
        calls: Arc<AtomicUsize>,
        started: Arc<tokio::sync::Notify>,
        resume: Arc<tokio::sync::Notify>,
    }
    #[async_trait]
    impl Provider for Api {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> Result<EventStream> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            let control = self.clone();
            Ok(Box::pin(async_stream::stream! {
                yield Ok(StreamEvent::ServingRoute {
                    model: "gpt-accepted".into(),
                    auth_method: if call == 2 { ServingAuth::Oauth } else { ServingAuth::ApiKey },
                });
                yield Ok(StreamEvent::ResolvedModel { model: format!("gpt-actual-{call}") });
                if call == 1 {
                    control.started.notify_one();
                    control.resume.notified().await;
                }
                yield Ok(StreamEvent::TextDelta("done".into()));
                yield Ok(StreamEvent::InputIncludesCache(true));
                yield Ok(StreamEvent::TokenUsage {
                    input_tokens: Some(123), output_tokens: Some(45),
                    cache_read_input_tokens: None, cache_creation_input_tokens: None,
                });
                if call != 2 {
                    yield Ok(StreamEvent::MeteredCost((call != 1).then_some(111222)));
                }
                yield Ok(StreamEvent::MessageEnd { stop_reason: Some("end_turn".into()) });
            }))
        }
        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(self.clone())
        }
        fn name(&self) -> &str {
            "OpenAI"
        }
        fn model(&self) -> String {
            "gpt-selected".into()
        }
        fn credential_mode(&self) -> jcode_provider_core::CredentialMode {
            jcode_provider_core::CredentialMode::ApiKey
        }
    }

    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let mut f = fixture_with(Arc::new(Api::default())).await;
    let id = &f.session_id;
    let info = || mobile_session_info(&f.host.sessions, id);
    let before = info().await?.0;
    assert_eq!(before["auth_method"], "api_key");
    assert!(before.get("session_api_cost").is_none());
    f.host.deliver(id, "first").await?;
    until_done(&mut f.events).await;
    f.host.deliver(id, "second").await?;
    timeout(Duration::from_secs(5), f.provider.started.notified()).await?;
    assert!(f.agent.try_lock().is_err());
    let (data, message) = timeout(Duration::from_secs(1), info()).await??;
    assert!(message.is_empty());
    let known = json!({"nanos":"111222","partial":false});
    assert_eq!(
        data,
        json!({"mobile_session":true,"session_id":id,"runtime":"local",
        "provider":"openai","model":"gpt-actual-1","auth_method":"api_key","session_api_cost":known})
    );
    let live = f.host.live_sessions().await;
    let contexts = timeout(Duration::from_secs(1), f.host.live_contexts(&live, "desk")).await?;
    let synced = serde_json::to_value(&contexts[id])?;
    assert_eq!(synced["session_api_cost"], known);
    assert_eq!(synced["provider"], "openai");
    assert_eq!(synced["model"], "gpt-actual-1");
    assert!(
        mobile_session_info(&f.host.sessions, "different")
            .await
            .is_err()
    );
    f.provider.resume.notify_one();
    until_done(&mut f.events).await;
    assert_eq!(
        info().await?.0["session_api_cost"],
        json!({"nanos":"111222","partial":true})
    );
    f.host.deliver(id, "subscription").await?;
    until_done(&mut f.events).await;
    let oauth = info().await?.0;
    assert_eq!(oauth["auth_method"], "oauth");
    assert!(oauth.get("session_api_cost").is_none());
    f.host.deliver(id, "metered again").await?;
    until_done(&mut f.events).await;
    assert_eq!(
        info().await?.0["session_api_cost"],
        json!({"nanos":"222444","partial":true})
    );
    assert_eq!(f.provider.calls.load(Ordering::SeqCst), 4);
    assert_eq!(f.agent.lock().await.provider_model(), "gpt-selected");
    f.agent.lock().await.rewind_to_message(2).unwrap();
    let rewound = info().await?.0;
    assert_eq!(rewound["model"], "gpt-selected");
    assert_eq!(rewound["session_api_cost"], known);
    f.agent.lock().await.undo_rewind().unwrap();
    assert_eq!(
        info().await?.0["session_api_cost"],
        json!({"nanos":"222444","partial":true})
    );
    f.agent.lock().await.clear();
    assert!(
        info().await.is_err(),
        "old ID during rekey must fail closed"
    );
    assert_eq!(f.provider.calls.load(Ordering::SeqCst), 4);
    Ok(())
}

#[tokio::test]
async fn message_for_a_session_mid_turn_is_queued_behind_that_turn() {
    let f = fixture().await;
    let queue = f.agent.lock().await.soft_interrupt_queue();
    f.host
        .swarm
        .members
        .write()
        .await
        .get_mut(&f.session_id)
        .unwrap()
        .status = "running".to_string();
    let running_turn = f.agent.lock().await;
    assert_eq!(
        f.host.live_sessions().await,
        vec![LiveSession {
            session_id: f.session_id.clone(),
            busy: true
        }]
    );

    // The running turn holds the agent lock. Its registered queue must still
    // accept a phone message without waiting for that turn to finish.
    f.host
        .soft_interrupt_queues
        .write()
        .await
        .insert(f.session_id.clone(), queue.clone());
    f.host
        .deliver_claimed_prompt(
            &f.session_id,
            "phone: also update the docs",
            vec![],
            false,
            "3d39d64e-8db0-474b-8883-2c563d09624d",
        )
        .await
        .unwrap();
    let queued = queue.lock().unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].content, "phone: also update the docs");
    assert!(queued[0].client_id.is_none());
    assert_eq!(
        queued[0].source,
        jcode_agent_runtime::SoftInterruptSource::User
    );
    assert!(!queued[0].urgent);
    drop(running_turn);
}

#[tokio::test(start_paused = true)]
async fn idle_session_that_is_briefly_locked_still_gets_a_turn() {
    let mut f = fixture().await;
    f.provider.queue_response(vec![
        StreamEvent::TextDelta("done".to_string()),
        StreamEvent::MessageEnd { stop_reason: None },
    ]);
    let agent = f.agent.clone();
    let attach = agent.lock_owned().await;
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(350)).await;
        drop(attach);
    });
    f.host.deliver(&f.session_id, "phone: hello").await.unwrap();
    tokio::time::resume();
    until_done(&mut f.events).await;
    assert!(transcript(&f.agent).await.contains("phone: hello"));
}

#[tokio::test(start_paused = true)]
async fn idle_session_that_stays_locked_refuses_instead_of_stranding_the_message() {
    let f = fixture().await;
    let queue = f.agent.lock().await.soft_interrupt_queue();
    f.host
        .soft_interrupt_queues
        .write()
        .await
        .insert(f.session_id.clone(), queue.clone());
    let stuck = f.agent.lock().await;
    let error = f
        .host
        .deliver(&f.session_id, "phone: hello")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("try again"), "{error}");
    assert!(
        queue.lock().unwrap().is_empty(),
        "an idle session never drains its queue, so nothing may be queued"
    );
    drop(stuck);
}

#[tokio::test]
async fn sessions_without_a_window_are_not_live_and_refuse_messages() {
    let f = fixture().await;
    let initial_count = f.agent.lock().await.message_count();
    {
        let mut members = f.host.swarm.members.write().await;
        let member = members.get_mut(&f.session_id).unwrap();
        member.event_txs.clear();
        let (closed, _) = mpsc::unbounded_channel();
        member.event_tx = closed;
    }
    assert!(f.host.live_sessions().await.is_empty());
    let error = f.host.deliver(&f.session_id, "hello").await.unwrap_err();
    assert!(error.to_string().contains("no longer open"), "{error}");

    let error = f
        .host
        .deliver("session_not_here", "hello")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no longer running"), "{error}");
    assert_eq!(f.agent.lock().await.message_count(), initial_count);
}

#[tokio::test]
async fn headless_sessions_are_live() {
    let f = fixture().await;
    {
        let mut members = f.host.swarm.members.write().await;
        let member = members.get_mut(&f.session_id).unwrap();
        member.event_txs.clear();
        let (closed, _) = mpsc::unbounded_channel();
        member.event_tx = closed;
        member.is_headless = true;
    }
    assert_eq!(f.host.live_sessions().await.len(), 1);
}

#[tokio::test]
async fn phone_photo_starts_same_session_turn_with_image_content() {
    let mut f = fixture().await;
    f.provider.queue_response(vec![
        StreamEvent::TextDelta("photo received".into()),
        StreamEvent::MessageEnd { stop_reason: None },
    ]);
    let images = vec![("image/png".to_string(), "aGk=".to_string())];
    f.host
        .deliver_images(&f.session_id, "", images)
        .await
        .unwrap();
    until_done(&mut f.events).await;
    let agent = f.agent.lock().await;
    assert_eq!(agent.session_id(), f.session_id);
    let transcript = format!("{:?}", agent.messages());
    assert!(transcript.contains("image/png"), "{transcript}");
    assert!(transcript.contains("aGk="), "{transcript}");
    assert!(transcript.contains("photo received"), "{transcript}");
}

#[tokio::test]
async fn phone_photo_is_preserved_in_busy_session_queue() {
    let f = fixture().await;
    let queue = f.agent.lock().await.soft_interrupt_queue();
    f.host
        .swarm
        .members
        .write()
        .await
        .get_mut(&f.session_id)
        .unwrap()
        .status = "running".into();
    f.host
        .soft_interrupt_queues
        .write()
        .await
        .insert(f.session_id.clone(), queue.clone());
    let _running = f.agent.lock().await;
    let images = vec![("image/jpeg".to_string(), "aGk=".to_string())];
    f.host
        .deliver_images(&f.session_id, "look", images.clone())
        .await
        .unwrap();
    let queued = queue.lock().unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].images, images);
    assert_eq!(queued[0].content, "look");
}
