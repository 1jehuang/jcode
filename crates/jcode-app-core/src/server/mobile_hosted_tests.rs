//! A live computer can still be waiting for proof of an earlier hosted turn.
use super::*;
use crate::mobile_sync::{self, MobileSyncState};
use crate::serverless_client::{
    ServerlessGatewayProvider as Hosted,
    continuity::tests::{
        FIRST, Fixture as Gateway, GRANT, SECOND, SID, add_tool_round, blocked,
        bound_mobile_command, snapshot,
    },
    unknown_turn_code, verified_history_refresh,
};
use crate::session::{Session, StoredDisplayRole};
use jcode_serverless::auth_proxy::GRANT_HEADER;
use jcode_serverless::gateway::{CAP_NATIVE_CONTINUITY_V1, CAP_TURN_STREAM_V1, TURN_ID_HEADER};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const FRESH: &str = "new message from phone";
const COMMAND: &str = "3d39d64e-8db0-474b-8883-2c563d09624d";

#[tokio::test]
async fn idle_phone_receipt_reaches_first_serverless_input_but_not_custom_origin() -> Result<()> {
    // Observe the same input as the real provider just before its HTTP spawn.
    // The loopback gateway itself must never see the receipt.
    struct Probe {
        hosted: Hosted,
        observed: StdMutex<Vec<Option<uuid::Uuid>>>,
    }
    #[async_trait]
    impl Provider for Probe {
        async fn complete(
            &self,
            messages: &[Message],
            tools: &[ToolDefinition],
            system: &str,
            resume: Option<&str>,
        ) -> Result<EventStream> {
            self.observed
                .lock()
                .unwrap()
                .push(bound_mobile_command(SID));
            self.hosted.complete(messages, tools, system, resume).await
        }
        fn set_session_id(&self, session: &str) {
            self.hosted.set_session_id(session);
        }
        fn name(&self) -> &str {
            self.hosted.name()
        }
        fn owns_agent_loop(&self) -> bool {
            self.hosted.owns_agent_loop()
        }
        fn fork(&self) -> Arc<dyn Provider> {
            self.hosted.fork()
        }
    }

    let gateway = Gateway::new().await?;
    let mut session = Session::create_with_id(SID.to_owned(), None, None);
    session.provider_key = Some("serverless".into());
    let provider = Arc::new(Probe {
        hosted: Hosted::from_env()?,
        observed: StdMutex::default(),
    });
    let agent = Agent::new_with_session(provider.clone(), Registry::empty(), session, None);
    let mut f = fixture_for_agent(provider, Arc::new(Mutex::new(agent))).await;
    f.host
        .deliver_claimed_prompt(SID, FRESH, vec![], false, COMMAND)
        .await?;
    finish_fresh_turn(&gateway, &mut f).await?;
    assert_eq!(
        *f.provider.observed.lock().unwrap(),
        [Some(uuid::Uuid::try_parse(COMMAND)?)]
    );
    assert!(!serde_json::to_string(&Session::load(SID)?.messages)?.contains(COMMAND));
    Ok(())
}

async fn setup() -> Result<(Gateway, Fixture<Hosted>)> {
    let gateway = Gateway::new().await?;
    mobile_sync::save_state(&MobileSyncState {
        enabled: true,
        ..Default::default()
    })?;
    let mut session = gateway.pending()?;
    add_tool_round(&mut session, "earlier");
    session.add_message_with_display_role(
        Role::User,
        Message::user("machine notification").content,
        Some(StoredDisplayRole::BackgroundTask),
    );
    add_tool_round(&mut session, "later");
    session.save()?;
    let provider = Arc::new(Hosted::from_env()?);
    let agent = Agent::new_with_session(provider.clone(), Registry::empty(), session, None);
    let f = fixture_for_agent(provider, Arc::new(Mutex::new(agent))).await;
    Ok((gateway, f))
}

async fn no_request(gateway: &Gateway) {
    assert!(
        timeout(Duration::from_millis(50), gateway.request())
            .await
            .is_err()
    );
}

// Drive the normal worker, preflight and POST. Only this one fresh turn gets
// a response. An inference stub cannot produce the required hosted reply ID.
async fn fresh_turn(gateway: &Gateway) -> Result<String> {
    let (mut worker, request) = gateway.request().await?;
    assert!(request.starts_with(&format!("POST /v1/sessions/{SID}/worker ")));
    worker
        .get_mut()
        .write_all(
            concat!(
                "HTTP/1.1 101 Switching Protocols\r\n",
                "Upgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n"
            )
            .as_bytes(),
        )
        .await?;
    let (health, request) = gateway.request().await?;
    assert!(request.starts_with("GET /health "));
    let caps = serde_json::json!({"capabilities":[
        "turn_context.v1", "turns.cancel.v1", "exact_route.v1", "turn_controls.v1",
        CAP_NATIVE_CONTINUITY_V1, CAP_TURN_STREAM_V1,
    ]})
    .to_string();
    Gateway::reply(health, "200 OK", &caps).await?;
    let (mut socket, headers) = gateway.request().await?;
    assert!(headers.starts_with(&format!("POST /v1/sessions/{SID}/turn ")));
    let header = |name: &str| {
        headers
            .lines()
            .filter_map(|s| s.split_once(": "))
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .unwrap()
            .1
    };
    assert_eq!(header(GRANT_HEADER), GRANT);
    assert!(!headers.to_ascii_lowercase().contains("x-jcode-resume:"));
    assert!(
        !headers
            .to_ascii_lowercase()
            .contains("x-jcode-mobile-command:")
    );
    assert!(!headers.contains(COMMAND));
    let id = header(TURN_ID_HEADER);
    assert_ne!(id, FIRST);
    let mut body = vec![0; header("content-length").parse()?];
    socket.read_exact(&mut body).await?;
    assert!(!std::str::from_utf8(&body)?.contains(COMMAND));
    let turn: serde_json::Value = serde_json::from_slice(&body)?;
    assert_eq!(turn["prompt"], FRESH);
    let reply = r#"{"response":"phone answer"}"#;
    Gateway::reply(socket, "200 OK", reply).await?;
    Ok(id.to_owned())
}

async fn deliver(
    gateway: &Gateway,
    f: &Fixture<Hosted>,
    response: serde_json::Value,
) -> Result<()> {
    let body = response.to_string();
    let (served, delivered) = timeout(Duration::from_secs(3), async {
        tokio::join!(
            gateway.respond("/continuity", "200 OK", &body),
            f.host.deliver(SID, FRESH)
        )
    })
    .await
    .expect("a receipt check, not four seconds of polling an idle lock");
    served?;
    delivered
}

fn refresh(events: &mut mpsc::UnboundedReceiver<ServerEvent>) -> String {
    let ServerEvent::Notification {
        notification_type:
            NotificationType::Message {
                channel: Some(channel),
                ..
            },
        message,
        ..
    } = events.try_recv().expect("refresh the attached computer")
    else {
        panic!("expected a history hint, not a new turn")
    };
    let witness = channel
        .strip_prefix(&format!("hosted-history/{SID}/"))
        .unwrap();
    assert!(verified_history_refresh(SID, witness));
    assert!(events.is_empty());
    message
}

#[tokio::test]
async fn lost_tool_receipt_prompts_local_review_without_exporting_the_challenge() -> Result<()> {
    let (gateway, mut f) = setup().await?;
    let before = transcript(&f.agent).await;
    let error = deliver(&gateway, &f, blocked("unknown_outcome", Some(FIRST)))
        .await
        .unwrap_err();
    let phone = format!("{error:#}");
    let code = unknown_turn_code(SID).expect("the original desktop can now review this turn");
    assert!(
        phone.contains("tool") && phone.contains("computer"),
        "{phone}"
    );
    assert!(!phone.contains("try again"));
    for text in [phone, refresh(&mut f.events)] {
        for private in [
            &code[..],
            SID,
            FIRST,
            FRESH,
            "private desktop input",
            "127.0.0.1",
        ] {
            assert!(!text.contains(private), "leaked {private}");
        }
    }
    assert!(f.agent.lock().await.claim_server_turn().is_err());
    assert_eq!(transcript(&f.agent).await, before);
    assert!(
        f.agent
            .lock()
            .await
            .soft_interrupt_queue()
            .lock()
            .unwrap()
            .is_empty()
    );
    no_request(&gateway).await;
    Ok(())
}

#[tokio::test]
async fn only_desktop_review_can_release_a_confirmed_unknown_tool_outcome() -> Result<()> {
    let (gateway, mut f) = setup().await?;
    let unknown = blocked("unknown_outcome", Some(FIRST));
    let before = transcript(&f.agent).await;
    assert!(deliver(&gateway, &f, unknown.clone()).await.is_err());
    refresh(&mut f.events);
    let code = unknown_turn_code(SID).unwrap();
    // Neither a second tap nor a contradictory failure receipt is consent.
    assert!(deliver(&gateway, &f, unknown.clone()).await.is_err());
    refresh(&mut f.events);
    assert!(
        deliver(&gateway, &f, blocked("failed", Some(FIRST)))
            .await
            .is_err()
    );
    assert!(f.events.is_empty());
    assert_eq!(transcript(&f.agent).await, before);
    assert_eq!(unknown_turn_code(SID).as_ref(), Some(&code));
    assert!(f.agent.lock().await.claim_server_turn().is_err());

    // Simulate the separate, explicit desktop action in this test home. It
    // requires its own authenticated GET and does not send the held input.
    let args = [SID.to_owned(), code];
    let body = unknown.to_string();
    timeout(Duration::from_secs(3), async {
        tokio::try_join!(
            gateway.respond("/continuity", "200 OK", &body),
            crate::server::client_session::acknowledge_hosted_turn(
                &f.agent,
                &f.host.sessions,
                SID,
                &args
            ),
        )
    })
    .await??;
    assert!(unknown_turn_code(SID).is_none());
    assert_eq!(transcript(&f.agent).await, before);
    no_request(&gateway).await;
    f.host.deliver(SID, FRESH).await?;
    finish_fresh_turn(&gateway, &mut f).await
}

#[tokio::test]
async fn replacing_the_agent_during_the_get_revokes_the_phone_send() -> Result<()> {
    let (gateway, f) = setup().await?;
    let before = serde_json::to_value(f.agent.lock().await.messages())?;
    let serve = async {
        let (socket, request) = gateway.request().await?;
        assert!(request.starts_with(&format!("GET /v1/sessions/{SID}/continuity ")));
        // No agent, member or registry lock may span the HTTP request.
        assert!(f.agent.try_lock().is_ok());
        assert!(f.host.swarm.members.try_write().is_ok());
        let replacement = Arc::new(Mutex::new(Agent::new_with_session(
            f.provider.clone(),
            Registry::empty(),
            Session::load(SID)?,
            None,
        )));
        f.host
            .sessions
            .write_for_test()
            .await
            .insert(SID.into(), replacement.clone());
        Gateway::reply(
            socket,
            "200 OK",
            &blocked("failed", Some(FIRST)).to_string(),
        )
        .await?;
        Ok::<_, anyhow::Error>(replacement)
    };
    let (served, delivered) = timeout(Duration::from_secs(3), async {
        tokio::join!(serve, f.host.deliver(SID, FRESH))
    })
    .await?;
    let replacement = served?;
    assert!(delivered.unwrap_err().to_string().contains("changed"));
    assert!(f.events.is_empty());
    for owner in [&f.agent, &replacement] {
        let agent = owner.lock().await;
        assert!(agent.claim_server_turn().is_err());
        assert_eq!(serde_json::to_value(agent.messages())?, before);
    }
    assert_eq!(serde_json::to_value(Session::load(SID)?.messages)?, before);
    no_request(&gateway).await;
    Ok(())
}

#[tokio::test]
async fn late_reply_is_restored_once_and_phone_input_is_held_for_review() -> Result<()> {
    let mut later_failure = snapshot("blocked", &[(FIRST, false)]);
    later_failure["reason"] = "failed".into();
    later_failure["failed_turn_id"] = SECOND.into();
    for body in [snapshot("ready", &[(FIRST, false)]), later_failure] {
        let (gateway, mut f) = setup().await?;
        let error = deliver(&gateway, &f, body).await.unwrap_err();
        assert!(error.to_string().contains("reply"), "{error}");
        refresh(&mut f.events);
        no_request(&gateway).await;
        let saved = serde_json::to_string(&Session::load(SID)?.messages)?;
        assert_eq!(saved.matches("same reply").count(), 1);
        assert!(!saved.contains(FRESH));
        assert!(f.agent.lock().await.claim_server_turn().is_ok());
    }
    Ok(())
}

#[tokio::test]
async fn only_a_confirmed_failure_of_the_pending_turn_allows_fresh_phone_input() -> Result<()> {
    let (gateway, mut f) = setup().await?;
    let mut active = snapshot("active", &[]);
    active["active_turn_id"] = FIRST.into();
    let mut divergent = snapshot("blocked", &[(SECOND, true)]);
    divergent["reason"] = "failed".into();
    divergent["failed_turn_id"] = FIRST.into();
    for response in [
        blocked("failed", Some(SECOND)),
        blocked("unknown_outcome", Some(SECOND)),
        blocked("interrupted", None),
        divergent,
        active,
    ] {
        let error = deliver(&gateway, &f, response).await.unwrap_err();
        assert!(error.to_string().contains("Not sent"), "{error}");
        assert!(f.agent.lock().await.claim_server_turn().is_err());
        assert!(unknown_turn_code(SID).is_none());
        no_request(&gateway).await;
        assert!(!transcript(&f.agent).await.contains(FRESH));
    }
    deliver(&gateway, &f, blocked("failed", Some(FIRST))).await?;
    finish_fresh_turn(&gateway, &mut f).await
}

async fn finish_fresh_turn<P>(gateway: &Gateway, f: &mut Fixture<P>) -> Result<()> {
    let id = timeout(Duration::from_secs(5), fresh_turn(gateway)).await??;
    let events = until_done(&mut f.events).await;
    assert_eq!(
        events
            .iter()
            .filter(|ev| matches!(ev, ServerEvent::PeerUserMessage { content, session_id: Some(owner) } if content == FRESH && owner == SID))
            .count(),
        1
    );
    assert_eq!(transcript(&f.agent).await.matches(FRESH).count(), 1);
    let saved = Session::load(SID)?;
    assert_eq!(
        saved.messages.last().unwrap().id,
        format!("message_hosted_{id}_reply")
    );
    no_request(gateway).await;
    Ok(())
}
