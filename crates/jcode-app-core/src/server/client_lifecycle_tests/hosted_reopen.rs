//! Exercise the same socket routes used by a desktop. Only explicit messages
//! may submit a prompt, never a reconnect or a continuity check.
use super::*;
use crate::serverless_client::{
    HOSTED_BUSY, UNKNOWN_TOOL_OUTCOME, UNVERIFIED,
    continuity::{
        notice::pending,
        seed_pending_for_test,
        tests::{FIRST, Fixture, SECOND, SID, blocked, snapshot},
    },
    conversation, pending_turn_id, unknown_turn_code, verified_history_refresh,
};
use crate::session::Session;
use tokio::time::timeout;

#[cfg(target_os = "linux")]
#[path = "relay_handoff.rs"]
mod relay_handoff;

type Submission = (String, serde_json::Value);

#[derive(Clone)]
enum Hosted {
    ReadOnly,
    FocusProbe(Arc<AtomicUsize>),
    Pending(mpsc::UnboundedSender<Submission>, Arc<tokio::sync::Notify>),
}

#[async_trait]
impl Provider for Hosted {
    fn name(&self) -> &str {
        "serverless"
    }
    fn owns_agent_loop(&self) -> bool {
        true
    }
    fn relays_remote_agent_activity(&self) -> bool {
        true
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
    async fn prewarm(&self, tools: &[ToolDefinition], system: &str) {
        if let Self::FocusProbe(calls) = self {
            assert!(tools.is_empty() && system.is_empty());
            calls.fetch_add(1, Ordering::SeqCst);
        }
    }
    async fn complete(
        &self,
        messages: &[Message],
        _: &[ToolDefinition],
        system: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let Self::Pending(requests, lost) = self else {
            panic!("a reconnect must not submit another model request")
        };
        let (prompt, context) = conversation::prepare_turn(messages, system)?;
        requests.send((prompt, context.current_message.expect("native input")))?;
        let lost = lost.clone();
        Ok(Box::pin(stream::once(async move {
            lost.notified().await;
            anyhow::bail!("hosted turn outcome unknown: turn stream interrupted")
        })))
    }
}

type Reader = BufReader<crate::transport::ReadHalf>;

#[tokio::test]
async fn hosted_composer_focus_only_prewarms_live_idle_serverless() -> Result<()> {
    async fn focus(
        reader: &mut Reader,
        writer: &mut crate::transport::WriteHalf,
        id: u64,
        focused: bool,
        hidden: bool,
    ) {
        let report = json!({"type":"client_focus", "id":id, "focused":focused, "hidden":hidden});
        send(writer, report).await;
        // A ping is an ordered barrier. Focus itself must not get a reply.
        send(writer, json!({"type":"ping", "id":id + 1})).await;
        loop {
            match receive(reader).await {
                ServerEvent::Pong { id: reply, .. } if reply == id + 1 => break,
                ServerEvent::Ack { id: reply } if reply == id => panic!("focus was acked"),
                event @ (ServerEvent::Error { .. } | ServerEvent::TurnStarted { .. }) => {
                    panic!("unexpected {event:?}")
                }
                _ => (),
            }
        }
    }

    let _lock = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let sessions = SessionAgents::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let (task, mut reader, mut writer) = daemon_connections_with_state(
        Hosted::FocusProbe(calls.clone()),
        sessions.clone(),
        Clients::default(),
        Default::default(),
    )();
    send(
        &mut writer,
        json!({"type":"subscribe", "id":1, "working_dir":home._home.path()}),
    )
    .await;
    while !matches!(receive(&mut reader).await, ServerEvent::Done { id: 1 }) {}
    let id = sessions.read().await.keys().next().unwrap().clone();
    let agent = sessions.read().await[&id].clone();
    let baseline = calls.load(Ordering::SeqCst);
    focus(&mut reader, &mut writer, 2, false, false).await;
    focus(&mut reader, &mut writer, 4, true, true).await;
    let turn = agent.lock().await.claim_server_turn()?;
    focus(&mut reader, &mut writer, 6, true, false).await;
    assert_eq!(calls.load(Ordering::SeqCst), baseline);
    drop(turn);
    focus(&mut reader, &mut writer, 8, true, false).await;
    assert_eq!(calls.load(Ordering::SeqCst), baseline + 1);
    assert!(sessions.remove_if_same(&id, &agent).await);
    focus(&mut reader, &mut writer, 10, true, false).await;
    assert_eq!(calls.load(Ordering::SeqCst), baseline + 1);
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    Ok(())
}

async fn history(reader: &mut Reader) -> Vec<String> {
    history_with_images(reader, &[]).await
}

async fn history_with_images(reader: &mut Reader, expected: &[(String, String)]) -> Vec<String> {
    loop {
        match receive(reader).await {
            ServerEvent::History {
                session_id,
                messages,
                images,
                was_interrupted,
                reload_recovery,
                ..
            } => {
                assert_eq!(session_id, SID);
                assert_ne!(was_interrupted, Some(true));
                assert!(reload_recovery.is_none());
                let images: Vec<_> = images.into_iter().map(|i| (i.media_type, i.data)).collect();
                assert_eq!(images, expected);
                return messages.into_iter().map(|m| m.content).collect();
            }
            event @ (ServerEvent::Error { .. } | ServerEvent::TurnStarted { .. }) => {
                panic!("unexpected {event:?}")
            }
            _ => (),
        }
    }
}

type Clients = Arc<RwLock<HashMap<String, ClientConnectionInfo>>>;

async fn subscribe(provider: Hosted, clients: Clients) -> TestConnection {
    subscribe_in(provider, clients, SessionAgents::default()).await
}

async fn subscribe_in(
    provider: Hosted,
    clients: Clients,
    sessions: SessionAgents,
) -> TestConnection {
    let (task, reader, mut writer) =
        daemon_connections_with_state(provider, sessions, clients, Default::default())();
    send(
        &mut writer,
        json!({"type":"subscribe", "id":1, "target_session_id": SID,
        "client_instance_id":"desktop-fixture", "supports_turn_identity":true}),
    )
    .await;
    (task, reader, writer)
}

async fn attach(f: &Fixture, response: serde_json::Value) -> Result<TestConnection> {
    f.pending()?;
    let (task, mut reader, writer) = subscribe(Hosted::ReadOnly, Clients::default()).await;
    let response = response.to_string();
    let (served, rows) = timeout(Duration::from_secs(10), async {
        tokio::join!(
            f.respond("/continuity", "200 OK", &response),
            history(&mut reader)
        )
    })
    .await?;
    served?;
    assert_eq!(rows, ["private desktop input"]);
    Ok((task, reader, writer))
}

async fn submit(
    reader: &mut Reader,
    writer: &mut crate::transport::WriteHalf,
    requests: &mut mpsc::UnboundedReceiver<Submission>,
    id: u64,
    prompt: &str,
    images: &[(String, String)],
    reconcile_turn: Option<&str>,
) -> Result<crate::protocol::TurnIdentity> {
    assert!(requests.is_empty(), "unsolicited model request");
    send(
        writer,
        json!({"type":"message", "id":id, "content":prompt, "images":images, "reconcile_turn":reconcile_turn}),
    )
    .await;
    let started = loop {
        match turn_payload(receive(reader).await) {
            ServerEvent::TurnStarted { identity } => break identity,
            event @ ServerEvent::Error { .. } => panic!("unexpected {event:?}"),
            _ => (),
        }
    };
    let (submitted, current) = timeout(Duration::from_secs(10), requests.recv())
        .await?
        .expect("provider submission");
    let expected = Message::user_with_images(prompt, images.to_vec());
    assert_eq!(submitted, prompt);
    assert_eq!(current["content"], json!(expected.content));
    Ok(started)
}

async fn cancel(reader: &mut Reader, writer: &mut crate::transport::WriteHalf, id: u64) {
    send(writer, json!({"type":"cancel", "id":id})).await;
    loop {
        match turn_payload(receive(reader).await) {
            ServerEvent::Interrupted => return,
            event @ (ServerEvent::Error { .. } | ServerEvent::TurnStarted { .. }) => {
                panic!("unexpected {event:?}")
            }
            _ => (),
        }
    }
}

async fn rejected(reader: &mut Reader, id: u64) -> String {
    loop {
        match turn_payload(receive(reader).await) {
            ServerEvent::Error {
                id: reply,
                message,
                retry_after_secs,
            } => {
                assert_eq!(id, reply);
                assert!(retry_after_secs.is_none());
                return message;
            }
            ServerEvent::Done { id: prior } if prior != id => (),
            event @ (ServerEvent::TurnStarted { .. }
            | ServerEvent::SoftInterruptInjected { .. }
            | ServerEvent::ContextMessageAdded { .. }
            | ServerEvent::Done { .. }) => panic!("unexpected {event:?}"),
            _ => (),
        }
    }
}

const ORIGINAL: &str = "cancel this desktop turn";
const FRESH: &str = "new desktop request";
const IMAGE_ONLY: &str = "[image 1]";

fn png() -> Vec<(String, String)> {
    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAACgAAAACCAIAAAClqwlqAAAAEklEQVR4nGMQUDAYEMQwUBYDACXEHgHR+y+wAAAAAElFTkSuQmCC";
    vec![("image/png".into(), PNG.into())]
}

async fn pending_stream(
    clients: Clients,
    lost_stream: bool,
) -> Result<(
    TestConnection,
    mpsc::UnboundedReceiver<Submission>,
    crate::protocol::TurnIdentity,
    String,
)> {
    let mut session = Session::create_with_id(SID.to_owned(), None, None);
    session.provider_key = Some("serverless".into());
    session.working_dir = Some(crate::storage::jcode_dir()?.display().to_string());
    session.save_prepared()?;

    let (tx, mut requests) = mpsc::unbounded_channel();
    let lost = Arc::new(tokio::sync::Notify::new());
    let (task, mut reader, mut writer) =
        subscribe(Hosted::Pending(tx, lost.clone()), clients).await;
    assert!(history(&mut reader).await.is_empty());
    let first = submit(
        &mut reader,
        &mut writer,
        &mut requests,
        2,
        ORIGINAL,
        &[],
        None,
    )
    .await?;
    // Model the pre-POST witness on the actual input row while its stream is open.
    let before = Session::load(SID)?;
    seed_pending_for_test(&before, FIRST)?;
    if lost_stream {
        lost.notify_one();
        assert!(
            rejected(&mut reader, 2)
                .await
                .contains("hosted turn outcome unknown:")
        );
    } else {
        cancel(&mut reader, &mut writer, 3).await;
    }
    assert_eq!(pending_turn_id(SID).as_deref(), Some(FIRST));
    Ok((
        (task, reader, writer),
        requests,
        first,
        before.messages.last().unwrap().id.clone(),
    ))
}

#[tokio::test]
async fn cancel_then_exact_failure_admits_only_fresh_input_on_the_same_socket() -> Result<()> {
    exact_failure_admits(false, FRESH, vec![]).await
}

#[tokio::test]
async fn cancel_then_stalled_receipt_rechecks_without_replaying_either_prompt() -> Result<()> {
    let f = Fixture::new().await?;
    let ((task, mut reader, mut writer), mut requests, first, _) =
        pending_stream(Clients::default(), false).await?;
    let check = async {
        // A connection can stay open without ever delivering response headers.
        let (_stalled, headers) = f.request().await?;
        assert!(headers.starts_with(&format!("GET /v1/sessions/{SID}/continuity HTTP/1.1")));
        assert_eq!(pending_turn_id(SID).as_deref(), Some(FIRST));
        f.respond(
            "/continuity",
            "200 OK",
            &blocked("failed", Some(FIRST)).to_string(),
        )
        .await
    };
    let ((), second) = timeout(Duration::from_secs(9), async {
        tokio::try_join!(
            check,
            submit(&mut reader, &mut writer, &mut requests, 4, FRESH, &[], None)
        )
    })
    .await??;
    assert_eq!(first.runtime_generation, second.runtime_generation);
    assert!(second.turn_id > first.turn_id);
    cancel(&mut reader, &mut writer, 5).await;
    send(&mut writer, json!({"type":"get_history", "id":6})).await;
    assert_eq!(history(&mut reader).await, [ORIGINAL, FRESH]);
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    assert!(requests.is_empty());
    Ok(())
}

#[tokio::test]
async fn stalled_checks_share_one_deadline_and_leave_the_draft_unsubmitted() -> Result<()> {
    let f = Fixture::new().await?;
    let ((task, mut reader, mut writer), mut requests, _, _) =
        pending_stream(Clients::default(), false).await?;
    send(
        &mut writer,
        json!({"type":"message", "id":4, "content":FRESH}),
    )
    .await;
    // Advance only once the connection is open. Keep every peer silent until
    // after the deadline so socket closure cannot trigger the retry instead.
    let mut peers = Vec::new();
    for seconds in [4, 4, 7] {
        let (peer, headers) = timeout(Duration::from_secs(3), f.request()).await??;
        assert!(headers.starts_with(&format!("GET /v1/sessions/{SID}/continuity HTTP/1.1")));
        peers.push(peer);
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(seconds) + Duration::from_millis(10)).await;
        tokio::time::resume();
    }
    assert_eq!(
        timeout(Duration::from_secs(2), rejected(&mut reader, 4)).await?,
        pending::TIMEOUT
    );
    assert!(requests.is_empty());
    assert_eq!(pending_turn_id(SID).as_deref(), Some(FIRST));
    send(&mut writer, json!({"type":"get_history", "id":5})).await;
    assert_eq!(history(&mut reader).await, [ORIGINAL]);

    // A later deliberate Enter can recover in the same chat, without using
    // the one-shot Stop hint or automatically draining the held draft.
    let failed = blocked("failed", Some(FIRST)).to_string();
    timeout(Duration::from_secs(5), async {
        tokio::try_join!(
            f.respond("/continuity", "200 OK", &failed),
            submit(
                &mut reader,
                &mut writer,
                &mut requests,
                6,
                FRESH,
                &[],
                Some(FIRST)
            )
        )
    })
    .await??;
    cancel(&mut reader, &mut writer, 7).await;
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    assert!(requests.is_empty());
    Ok(())
}

#[tokio::test]
async fn cancel_then_exact_failure_admits_image_only_input_once_on_the_same_socket() -> Result<()> {
    exact_failure_admits(false, IMAGE_ONLY, png()).await
}

#[tokio::test]
async fn lost_stream_then_exact_failure_admits_only_fresh_input_on_the_same_socket() -> Result<()> {
    exact_failure_admits(true, FRESH, vec![]).await
}

async fn exact_failure_admits(
    lost_stream: bool,
    fresh: &str,
    images: Vec<(String, String)>,
) -> Result<()> {
    let f = Fixture::new().await?;
    let ((task, mut reader, mut writer), mut requests, first, original_id) =
        pending_stream(Clients::default(), lost_stream).await?;

    // The new submission must not reach the provider before the authenticated response.
    let mut failed = blocked("failed", Some(FIRST));
    // A desktop launched with an Anthropic grant can switch to an OpenAI model.
    failed["provider"] = "openai".into();
    let failed = failed.to_string();
    let second = timeout(Duration::from_secs(10), async {
        let follow_up = submit(
            &mut reader,
            &mut writer,
            &mut requests,
            4,
            fresh,
            &images,
            lost_stream.then_some(FIRST),
        );
        tokio::pin!(follow_up);
        tokio::select! {
            biased;
            served = f.respond("/continuity", "200 OK", &failed) => served?,
            early = &mut follow_up => panic!("follow-up before continuity check: {early:?}"),
        }
        follow_up.await
    })
    .await??;
    assert_eq!(second.runtime_generation, first.runtime_generation);
    assert!(second.turn_id > first.turn_id);

    // A duplicate can arrive while the new turn owns the stream, or after
    // it ends. Neither is permission to reuse a settled witness.
    let replay = json!({"type":"message", "id":7, "content":fresh, "reconcile_turn":FIRST});
    if lost_stream {
        send(&mut writer, replay.clone()).await;
        assert_eq!(rejected(&mut reader, 7).await, UNVERIFIED);
    }
    cancel(&mut reader, &mut writer, 5).await;
    if lost_stream {
        send(&mut writer, replay).await;
        assert_eq!(rejected(&mut reader, 7).await, UNVERIFIED);
    }
    send(&mut writer, json!({"type":"get_history", "id":6})).await;
    assert_eq!(
        history_with_images(&mut reader, &images).await,
        [ORIGINAL, fresh]
    );
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    assert!(requests.is_empty(), "duplicate model request");
    let saved = Session::load(SID)?;
    let rows = saved.visible_conversation_messages();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, original_id);
    assert_ne!(rows[0].id, rows[1].id);
    assert_eq!(
        rows[0].content.as_slice(),
        Message::user(ORIGINAL).content.as_slice()
    );
    assert_eq!(
        rows[1].content.as_slice(),
        Message::user_with_images(fresh, images).content.as_slice()
    );
    Ok(())
}

#[tokio::test]
async fn cancel_with_unknown_effect_keeps_new_input_out_of_history_and_releases_busy_flag()
-> Result<()> {
    unknown_effect_stays_fenced(false).await
}

#[tokio::test]
async fn lost_stream_exposes_only_a_local_acknowledgement_and_never_sends_held_input() -> Result<()>
{
    unknown_effect_stays_fenced(true).await
}

async fn unknown_effect_stays_fenced(lost_stream: bool) -> Result<()> {
    let f = Fixture::new().await?;
    let clients = Clients::default();
    let ((task, mut reader, mut writer), requests, _, original_id) =
        pending_stream(clients.clone(), lost_stream).await?;
    let mut challenge = None;
    for (id, prompt, images) in [(4, IMAGE_ONLY, png()), (5, FRESH, vec![])] {
        let observed = (lost_stream && id == 4).then_some(FIRST);
        send(
            &mut writer,
            json!({"type":"message", "id":id, "content":prompt, "images":images, "reconcile_turn":observed}),
        )
        .await;
        if id == 4 {
            let body = blocked("unknown_outcome", Some(FIRST)).to_string();
            if lost_stream {
                // The authenticated read can easily outlast the two-second
                // idle-lock budget. The held message must still stay local.
                tokio::time::sleep(Duration::from_millis(2200)).await;
            }
            timeout(
                Duration::from_secs(5),
                f.respond("/continuity", "200 OK", &body),
            )
            .await??;
        }
        let message = rejected(&mut reader, id).await;
        assert_eq!(
            message,
            if id == 4 {
                UNKNOWN_TOOL_OUTCOME
            } else {
                UNVERIFIED
            }
        );
        assert!(pending_turn_id(SID).is_none());
        let code = unknown_turn_code(SID).expect("confirmed tool loss requires explicit review");
        assert_eq!(&code, challenge.get_or_insert(code.clone()));
        assert!(!message.contains(&code));
    }
    send(&mut writer, json!({"type":"get_history", "id":6})).await;
    assert_eq!(history(&mut reader).await, [ORIGINAL]);
    assert!(
        !clients
            .read()
            .await
            .values()
            .find(|c| c.session_id == SID)
            .unwrap()
            .is_processing
    );
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    assert!(requests.is_empty());
    let session = Session::load(SID)?;
    assert_eq!(session.messages.last().unwrap().id, original_id);
    assert!(!crate::session::has_rendered_images(&session));
    assert!(crate::serverless_client::continuity::admit(&session, "serverless").is_err());
    Ok(())
}

#[tokio::test]
async fn idle_followup_cannot_clear_a_different_turn_or_send_under_recovered_history() -> Result<()>
{
    let f = Fixture::new().await?;
    let ((task, mut reader, mut writer), requests, _, _) =
        pending_stream(Clients::default(), true).await?;
    // A timer, a reminder, a context append or a stale desktop cannot even
    // initiate the GET, let alone submit an input or create a challenge.
    for request in [
        json!({"type":"message", "id":4, "content":FRESH}),
        json!({"type":"message", "id":4, "content":FRESH, "reconcile_turn":FIRST, "system_reminder":"continue"}),
        json!({"type":"message", "id":4, "content":FRESH, "reconcile_turn":FIRST, "no_reply":true}),
        json!({"type":"message", "id":4, "content":"  ", "reconcile_turn":FIRST}),
        json!({"type":"message", "id":4, "content":crate::todo::SWARM_PARALLELISM_NUDGE_MESSAGE, "reconcile_turn":FIRST}),
        json!({"type":"message", "id":4, "content":FRESH, "reconcile_turn":SECOND}),
    ] {
        send(&mut writer, request).await;
        tokio::select! {
            _ = f.respond("/continuity", "200 OK", "{}") => panic!("unexpected receipt check"),
            message = rejected(&mut reader, 4) => assert_eq!(message, UNVERIFIED),
        }
    }
    let mut active = snapshot("active", &[]);
    active["active_turn_id"] = FIRST.into();
    let mut advanced = snapshot("blocked", &[(SECOND, true)]);
    advanced["reason"] = "unknown_outcome".into();
    advanced["failed_turn_id"] = FIRST.into();
    for (body, expected) in [
        (active, pending::ACTIVE),
        (advanced, pending::MISMATCH),
        (blocked("failed", Some(SECOND)), pending::MISMATCH),
        (blocked("interrupted", None), pending::INTERRUPTED),
        (snapshot("ready", &[(FIRST, false)]), pending::REPLY),
    ] {
        send(
            &mut writer,
            json!({"type":"message", "id":5, "content":FRESH, "reconcile_turn":FIRST}),
        )
        .await;
        timeout(
            Duration::from_secs(5),
            f.respond("/continuity", "200 OK", &body.to_string()),
        )
        .await??;
        assert_eq!(rejected(&mut reader, 5).await, expected);
        assert_eq!(pending_turn_id(SID).as_deref(), Some(FIRST));
        assert!(unknown_turn_code(SID).is_none());
    }
    send(&mut writer, json!({"type":"get_history", "id":6})).await;
    assert_eq!(history(&mut reader).await, [ORIGINAL]);
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    assert!(requests.is_empty());
    assert_eq!(Session::load(SID)?.visible_conversation_messages().len(), 1);
    Ok(())
}

#[tokio::test]
async fn last_viewer_releases_the_sleeping_observer_before_the_next_poll() -> Result<()> {
    let f = Fixture::new().await?;
    let mut active = snapshot("active", &[]);
    active["active_turn_id"] = FIRST.into();
    let (task, mut reader, mut writer) = attach(&f, active).await?;
    // Ensure Subscribe has actually armed the delayed observer.
    send(&mut writer, json!({"type":"get_history", "id":2})).await;
    assert_eq!(history(&mut reader).await, ["private desktop input"]);
    let key = crate::serverless_client::HostedTurnKey::for_session(SID);
    assert!(matches!(
        key.reserve_local_resume(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    let file = key
        .reserve_local_resume()
        .expect("stale observer after EOF");
    assert_eq!(file.metadata()?.len(), 0);
    assert_eq!(pending_turn_id(SID).as_deref(), Some(FIRST));
    assert_eq!(Session::load(SID)?.visible_conversation_messages().len(), 1);
    Ok(())
}

#[tokio::test]
async fn immediate_receipt_read_survives_the_deferred_history_save() -> Result<()> {
    let f = Fixture::new().await?;
    f.pending()?;
    let sessions = SessionAgents::default();
    let (task, mut reader, mut writer) =
        subscribe_in(Hosted::ReadOnly, Clients::default(), sessions.clone()).await;
    let mut active = snapshot("active", &[]);
    active["active_turn_id"] = FIRST.into();
    let body = active.to_string();
    let (served, rows) = tokio::join!(
        f.respond("/continuity", "200 OK", &body),
        history(&mut reader)
    );
    served?;
    assert_eq!(rows, ["private desktop input"]);
    // Finish Subscribe before pinning the same lock as persist_restored_session.
    send(&mut writer, json!({"type":"get_history", "id":2})).await;
    assert_eq!(history(&mut reader).await, rows);
    let agent = sessions.read().await.get(SID).cloned().unwrap();
    let checkpoint = agent.lock().await;
    assert!(checkpoint.server_turn_observer().active().is_none());
    send(
        &mut writer,
        json!({"type":"message", "id":3, "content":FRESH, "reconcile_turn":FIRST}),
    )
    .await;
    while !matches!(receive(&mut reader).await, ServerEvent::Ack { id: 3 }) {}
    tokio::task::yield_now().await;
    drop(checkpoint);
    tokio::select! {
        biased;
        served = f.respond("/continuity", "200 OK", &body) => served?,
        early = rejected(&mut reader, 3) => panic!("idle checkpoint prevented receipt read: {early}"),
    }
    assert_eq!(rejected(&mut reader, 3).await, pending::ACTIVE);
    assert_eq!(pending_turn_id(SID).as_deref(), Some(FIRST));

    // An exact failure must not admit input if the owner retired during the GET.
    send(
        &mut writer,
        json!({"type":"message", "id":4, "content":FRESH, "reconcile_turn":FIRST}),
    )
    .await;
    let (peer, headers) = timeout(Duration::from_secs(2), f.request()).await??;
    assert!(headers.starts_with(&format!("GET /v1/sessions/{SID}/continuity ")));
    assert!(sessions.remove_if_same(SID, &agent).await);
    Fixture::reply(peer, "200 OK", &blocked("failed", Some(FIRST)).to_string()).await?;
    assert_eq!(rejected(&mut reader, 4).await, UNVERIFIED);
    assert_eq!(pending_turn_id(SID).as_deref(), Some(FIRST));
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    assert_eq!(Session::load(SID)?.visible_conversation_messages().len(), 1);
    Ok(())
}

#[tokio::test]
async fn reopened_watcher_can_check_a_fresh_followup_before_its_next_poll() -> Result<()> {
    let f = Fixture::new().await?;
    f.pending()?;
    let (tx, mut requests) = mpsc::unbounded_channel();
    let (task, mut reader, mut writer) =
        subscribe(Hosted::Pending(tx, Default::default()), Clients::default()).await;
    let mut active = snapshot("active", &[]);
    active["active_turn_id"] = FIRST.into();
    let body = active.to_string();
    let (served, rows) = timeout(Duration::from_secs(10), async {
        tokio::join!(
            f.respond("/continuity", "200 OK", &body),
            history(&mut reader)
        )
    })
    .await?;
    served?;
    assert_eq!(rows, ["private desktop input"]);

    // Restored queues have no receipt witness. They cannot borrow the
    // observer's reservation or silently send, even on this same socket.
    send(
        &mut writer,
        json!({"type":"message", "id":2, "content":"queued"}),
    )
    .await;
    assert_eq!(rejected(&mut reader, 2).await, HOSTED_BUSY);
    send(
        &mut writer,
        json!({"type":"message", "id":3, "content":"while active", "reconcile_turn":FIRST}),
    )
    .await;
    tokio::select! {
        biased;
        served = f.respond("/continuity", "200 OK", &body) => served?,
        early = rejected(&mut reader, 3) => panic!("watcher blocked a witnessed read: {early}"),
    }
    assert_eq!(rejected(&mut reader, 3).await, pending::ACTIVE);
    assert_eq!(pending_turn_id(SID).as_deref(), Some(FIRST));
    assert_eq!(Session::load(SID)?.visible_conversation_messages().len(), 1);
    assert!(requests.is_empty());

    // A definitive failure can arrive before the next periodic GET. Only
    // this fresh, explicitly witnessed input may take the normal send path.
    let failed = blocked("failed", Some(FIRST)).to_string();
    timeout(Duration::from_secs(10), async {
        let (served, started) = tokio::join!(
            f.respond("/continuity", "200 OK", &failed),
            submit(
                &mut reader,
                &mut writer,
                &mut requests,
                4,
                FRESH,
                &[],
                Some(FIRST)
            ),
        );
        served?;
        started
    })
    .await??;
    cancel(&mut reader, &mut writer, 5).await;
    send(&mut writer, json!({"type":"get_history", "id":6})).await;
    assert_eq!(history(&mut reader).await, ["private desktop input", FRESH]);
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    assert!(requests.is_empty());
    Ok(())
}

async fn verified_refresh(reader: &mut Reader) -> String {
    loop {
        match turn_payload(receive(reader).await) {
            ServerEvent::Notification {
                notification_type:
                    crate::protocol::NotificationType::Message {
                        channel: Some(channel),
                        ..
                    },
                ..
            } if channel.starts_with("hosted-history/") => {
                let witness = channel
                    .strip_prefix(&format!("hosted-history/{SID}/"))
                    .unwrap();
                assert!(verified_history_refresh(SID, witness));
                return channel;
            }
            event @ (ServerEvent::Error { .. }
            | ServerEvent::TurnStarted { .. }
            | ServerEvent::PeerUserMessage { .. }
            | ServerEvent::SoftInterruptInjected { .. }
            | ServerEvent::History { .. }) => panic!("unexpected {event:?}"),
            _ => (),
        }
    }
}

#[tokio::test]
async fn cold_attach_then_delayed_terminal_issues_a_verified_refresh_not_a_second_turn()
-> Result<()> {
    let f = Fixture::new().await?;
    let mut active = snapshot("active", &[]);
    active["active_turn_id"] = FIRST.into();
    let (task, mut reader, mut writer) = attach(&f, active).await?;
    let ready = snapshot("ready", &[(FIRST, false), (SECOND, true)]).to_string();
    timeout(
        Duration::from_secs(8),
        f.respond("/continuity", "200 OK", &ready),
    )
    .await??;
    verified_refresh(&mut reader).await;
    for id in 2..=3 {
        send(&mut writer, json!({"type":"get_history", "id":id})).await;
        assert_eq!(
            history(&mut reader).await,
            [
                "private desktop input",
                "same reply",
                "same prompt",
                "same reply"
            ]
        );
    }
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    assert_eq!(Session::load(SID)?.messages.len(), 4);
    Ok(())
}

// A failed bootstrap leaves the witnessed input intact but no running reader.
async fn unwatched(f: &Fixture, connection: TestConnection) -> Result<TestConnection> {
    f.pending()?;
    let (task, mut reader, mut writer) = connection;
    send(
        &mut writer,
        json!({"type":"subscribe", "id":1, "target_session_id":SID}),
    )
    .await;
    timeout(
        Duration::from_secs(5),
        f.respond("/continuity", "403 Forbidden", "{}"),
    )
    .await??;
    assert_eq!(history(&mut reader).await, ["private desktop input"]);
    Ok((task, reader, writer))
}

#[tokio::test]
async fn active_followup_watches_once_and_refreshes_both_viewers_without_sending() -> Result<()> {
    let f = Fixture::new().await?;
    let sessions = SessionAgents::default();
    let (tx, requests) = mpsc::unbounded_channel();
    let connect = daemon_connections_with_state(
        Hosted::Pending(tx, Default::default()),
        sessions.clone(),
        Clients::default(),
        Default::default(),
    );
    let (task, mut reader, mut writer) = unwatched(&f, connect()).await?;
    let agent = sessions.read().await[SID].clone();
    assert!(agent.lock().await.hosted_watch.upgrade().is_none());
    let mut active = snapshot("active", &[]);
    active["active_turn_id"] = FIRST.into();
    let body = active.to_string();
    for id in [2, 3] {
        send(
            &mut writer,
            json!({"type":"message", "id":id, "content":FRESH, "reconcile_turn":FIRST}),
        )
        .await;
        timeout(
            Duration::from_secs(5),
            f.respond("/continuity", "200 OK", &body),
        )
        .await??;
        assert_eq!(rejected(&mut reader, id).await, pending::ACTIVE);
        assert_eq!(agent.lock().await.hosted_watch.strong_count(), 1);
        assert_eq!(pending_turn_id(SID).as_deref(), Some(FIRST));
        assert!(requests.is_empty());
    }
    // A new viewer must join the same observer, not bootstrap a second GET.
    let (viewer, mut rx, mut tx) = connect();
    send(
        &mut tx,
        json!({"type":"subscribe", "id":1, "target_session_id":SID, "require_live":true}),
    )
    .await;
    tokio::select! {
        _ = f.request() => panic!("unexpected bootstrap request"),
        rows = history(&mut rx) => assert_eq!(rows, ["private desktop input"]),
    }
    assert_eq!(agent.lock().await.hosted_watch.strong_count(), 1);
    let ready = snapshot("ready", &[(FIRST, false)]).to_string();
    timeout(
        Duration::from_secs(8),
        f.respond("/continuity", "200 OK", &ready),
    )
    .await??;
    assert_eq!(
        verified_refresh(&mut reader).await,
        verified_refresh(&mut rx).await
    );
    for (reader, writer) in [(&mut reader, &mut writer), (&mut rx, &mut tx)] {
        send(writer, json!({"type":"get_history", "id":4})).await;
        assert_eq!(
            history(reader).await,
            ["private desktop input", "same reply"]
        );
    }
    assert!(pending_turn_id(SID).is_none());
    assert!(agent.lock().await.hosted_watch.upgrade().is_none());
    assert!(
        timeout(Duration::from_millis(100), f.request())
            .await
            .is_err()
    );
    drop((rx, tx));
    timeout(Duration::from_secs(10), viewer).await???;
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    assert!(requests.is_empty());
    assert_eq!(Session::load(SID)?.visible_conversation_messages().len(), 2);
    Ok(())
}

#[tokio::test]
async fn active_followup_does_not_install_a_watcher_on_a_retired_runtime() -> Result<()> {
    let f = Fixture::new().await?;
    let sessions = SessionAgents::default();
    let connect = daemon_connections_with_state(
        Hosted::ReadOnly,
        sessions.clone(),
        Clients::default(),
        Default::default(),
    );
    let (task, mut reader, mut writer) = unwatched(&f, connect()).await?;
    let agent = sessions.read().await[SID].clone();
    send(
        &mut writer,
        json!({"type":"message", "id":2, "content":FRESH, "reconcile_turn":FIRST}),
    )
    .await;
    let (peer, headers) = timeout(Duration::from_secs(5), f.request()).await??;
    assert!(headers.starts_with(&format!("GET /v1/sessions/{SID}/continuity ")));
    assert!(sessions.remove_if_same(SID, &agent).await);
    let mut active = snapshot("active", &[]);
    active["active_turn_id"] = FIRST.into();
    Fixture::reply(peer, "200 OK", &active.to_string()).await?;
    assert_eq!(rejected(&mut reader, 2).await, pending::ACTIVE);
    assert!(agent.lock().await.hosted_watch.upgrade().is_none());
    let key = crate::serverless_client::HostedTurnKey::for_session(SID);
    drop(
        key.reserve_local_resume()
            .expect("retired runtime retained reader"),
    );
    assert_eq!(pending_turn_id(SID).as_deref(), Some(FIRST));
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    Ok(())
}

#[tokio::test]
async fn reply_followup_requires_a_fresh_read_and_never_sends_held_input() -> Result<()> {
    let f = Fixture::new().await?;
    let ((task, mut reader, mut writer), requests, _, _) =
        pending_stream(Clients::default(), true).await?;
    send(
        &mut writer,
        json!({"type":"message", "id":4, "content":FRESH, "reconcile_turn":FIRST}),
    )
    .await;
    let ready = snapshot("ready", &[(FIRST, false)]).to_string();
    timeout(
        Duration::from_secs(5),
        f.respond("/continuity", "200 OK", &ready),
    )
    .await??;
    assert_eq!(rejected(&mut reader, 4).await, pending::REPLY);
    assert_eq!(pending_turn_id(SID).as_deref(), Some(FIRST));
    send(&mut writer, json!({"type":"get_history", "id":5})).await;
    assert_eq!(history(&mut reader).await, [ORIGINAL]);
    timeout(
        Duration::from_secs(8),
        f.respond("/continuity", "200 OK", &ready),
    )
    .await??;
    verified_refresh(&mut reader).await;
    send(&mut writer, json!({"type":"get_history", "id":6})).await;
    assert_eq!(history(&mut reader).await, [ORIGINAL, "same reply"]);
    assert!(pending_turn_id(SID).is_none());
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    assert!(requests.is_empty());
    Ok(())
}

async fn control(reader: &mut Reader, id: u64) -> bool {
    loop {
        match receive(reader).await {
            ServerEvent::Error { id: reply, .. } if reply == id => return false,
            ServerEvent::RuntimeCommandResult {
                id: reply,
                command,
                data,
                ..
            } if reply == id => {
                assert_eq!(command, "acknowledge_turn");
                assert_eq!(data, json!({"acknowledged":true}));
                return true;
            }
            ServerEvent::TurnStarted { .. } => panic!("acknowledgement submitted a turn"),
            _ => (),
        }
    }
}

#[tokio::test]
async fn acknowledgement_rechecks_the_original_unknown_effect_and_is_single_use() -> Result<()> {
    let f = Fixture::new().await?;
    let unknown = blocked("unknown_outcome", Some(FIRST));
    let (task, mut reader, mut writer) = attach(&f, unknown.clone()).await?;
    let code = unknown_turn_code(SID).expect("confirmed terminal warning");
    let command = |id: u64, sid: &str, code: &str| json!({"type":"runtime_command", "id":id, "command":"acknowledge_turn", "args":[sid,code]});
    for (id, sid, attempt) in [(2, "session_other", code.as_str()), (3, SID, "wrong")] {
        send(&mut writer, command(id, sid, attempt)).await;
        assert!(!control(&mut reader, id).await);
        assert_eq!(unknown_turn_code(SID).as_ref(), Some(&code));
    }
    for (id, body, expected) in [
        (4, blocked("failed", Some(FIRST)), false),
        (5, unknown, true),
    ] {
        send(&mut writer, command(id, SID, &code)).await;
        timeout(
            Duration::from_secs(5),
            f.respond("/continuity", "200 OK", &body.to_string()),
        )
        .await??;
        assert_eq!(control(&mut reader, id).await, expected);
        assert_eq!(unknown_turn_code(SID).is_none(), expected);
    }
    send(&mut writer, command(6, SID, &code)).await;
    assert!(!control(&mut reader, 6).await);
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    assert_eq!(Session::load(SID)?.messages.len(), 1);
    Ok(())
}

#[tokio::test]
async fn acknowledgement_during_reopen_poll_waits_for_a_fresh_review() -> Result<()> {
    review_during_poll(false).await
}

#[tokio::test]
async fn acknowledgement_during_reopen_poll_rejects_retired_runtime() -> Result<()> {
    review_during_poll(true).await
}

async fn review_during_poll(retire: bool) -> Result<()> {
    use crate::server::client_session::acknowledge_hosted_turn;

    let f = Fixture::new().await?;
    let unknown = blocked("unknown_outcome", Some(FIRST));
    let (task, reader, writer) = attach(&f, unknown.clone()).await?;
    let code = unknown_turn_code(SID).unwrap();
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;

    // A transient bootstrap failure leaves the original review intact and
    // arms the real background observer. Hold its GET until review starts.
    let sessions = SessionAgents::default();
    let (task, mut reader, writer) =
        subscribe_in(Hosted::ReadOnly, Clients::default(), sessions.clone()).await;
    timeout(
        Duration::from_secs(5),
        f.respond("/continuity", "503 Unavailable", "{}"),
    )
    .await??;
    assert_eq!(history(&mut reader).await, ["private desktop input"]);
    let agent = sessions.read().await.get(SID).cloned().unwrap();
    let (peer, headers) = timeout(Duration::from_secs(8), f.request()).await??;
    assert!(headers.starts_with(&format!("GET /v1/sessions/{SID}/continuity ")));
    let wrong = [SID.to_owned(), format!("{code}x")];
    assert!(
        acknowledge_hosted_turn(&agent, &sessions, SID, &wrong)
            .await
            .is_err()
    );
    assert_eq!(unknown_turn_code(SID).as_ref(), Some(&code));

    let args = [SID.to_owned(), code.clone()];
    let review = acknowledge_hosted_turn(&agent, &sessions, SID, &args);
    tokio::pin!(review);
    assert!(
        futures::poll!(&mut review).is_pending(),
        "review did not wait for the observer"
    );
    if retire {
        assert!(sessions.remove_if_same(SID, &agent).await);
    }
    let body = unknown.to_string();
    Fixture::reply(peer, "200 OK", &body).await?;
    let result = timeout(Duration::from_secs(5), async {
        tokio::select! {
            early = &mut review => {
                assert!(retire, "review finished without its own GET: {early:?}");
                early
            }
            served = f.respond("/continuity", "200 OK", &body) => {
                served.unwrap();
                review.await
            }
        }
    })
    .await?;
    assert_eq!(result.is_ok(), !retire, "{result:?}");
    assert_eq!(unknown_turn_code(SID), retire.then_some(code));
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    assert_eq!(Session::load(SID)?.messages.len(), 1);
    assert!(
        timeout(Duration::from_millis(100), f.request())
            .await
            .is_err()
    );
    Ok(())
}
