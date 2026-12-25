use super::*;
use crate::protocol::{ServerEvent, TurnIdentity};
use crate::server::{SessionControlHandle, session_manager::SessionManager};
use jcode_provider_core::ResolvedCredential::{self, ApiKey, Oauth};

const MODEL: &str = "gpt-6.3-astra";
const SESSION: &str = "session_busy_hosted_identity";

/// The connection fork retains the configured OAuth pin, not the receipt.
struct HostedProvider {
    served_api: bool,
}

#[async_trait]
impl Provider for HostedProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        anyhow::bail!("an attachment must not start inference")
    }

    fn name(&self) -> &str {
        "serverless"
    }

    fn model(&self) -> String {
        MODEL.into()
    }

    fn serving_model(&self) -> Option<String> {
        self.served_api.then(|| "gpt-6.3-astra-verified".into())
    }

    fn serving_provider(&self) -> Option<String> {
        Some("openai".into())
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self { served_api: false })
    }

    fn serving_account_key(&self) -> Option<String> {
        self.served_api.then(|| "openai-api".into())
    }

    fn active_resolved_credential(&self) -> Option<ResolvedCredential> {
        Some(if self.served_api { ApiKey } else { Oauth })
    }

    fn oauth_account_label(&self) -> Option<String> {
        Some("configured".into())
    }

    fn serving_oauth_account_label(&self) -> Option<String> {
        if self.served_api {
            None
        } else {
            self.oauth_account_label()
        }
    }
}

enum Snapshot {
    History,
    Catalog,
}

#[expect(
    clippy::await_holding_lock,
    reason = "serialize temporary test storage and hold the agent for the entire active turn"
)]
async fn busy_snapshot(request: Snapshot) -> Result<(TurnIdentity, Vec<ServerEvent>)> {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::TempDir::new()?;
    let runtime = tempfile::TempDir::new()?;
    let _env = ReloadHistoryEnvGuard::new(home.path(), runtime.path());
    let live: Arc<dyn Provider> = Arc::new(HostedProvider { served_api: true });
    let placeholder = live.fork();
    let mut session = crate::session::Session::create_with_id(SESSION.into(), None, None);
    session.provider_key = Some("openai".into());
    session.route_api_method = Some("openai-oauth@configured".into());
    session.add_message(
        crate::message::Role::User,
        vec![crate::message::ContentBlock::Text {
            text: "in progress".into(),
            cache_control: None,
        }],
    );
    let agent = Arc::new(Mutex::new(Agent::new_with_session(
        live,
        Registry::empty(),
        session.clone(),
        None,
    )));
    // A stale persisted model would cause the TUI to reject the live confirmation.
    session.model = Some("stale-persisted-model".into());
    session.save()?;
    let sessions = Arc::new(SessionManager::from_agents(HashMap::from([(
        SESSION.into(),
        agent.clone(),
    )])));
    let busy = agent.lock().await;
    let _control = SessionControlHandle::new(
        SESSION,
        busy.soft_interrupt_queue(),
        busy.background_tool_signal(),
        busy.graceful_shutdown_signal(),
    )
    .with_provider(busy.provider_handle());
    let lease = busy.claim_server_turn().unwrap();
    let (stream, mut peer) = crate::transport::stream_pair()?;
    let (_, write) = stream.into_split();
    let writer = Arc::new(Mutex::new(write));
    let reply = tokio::time::timeout(Duration::from_secs(2), async {
        match request {
            Snapshot::History => {
                handle_get_history(
                    42,
                    SESSION,
                    false,
                    &agent,
                    &placeholder,
                    &sessions,
                    &Arc::new(RwLock::new(HashMap::new())),
                    &Arc::new(RwLock::new(1)),
                    &writer,
                    "test-server",
                    "test",
                    None,
                    super::super::HistoryPayloadMode::Full,
                    false,
                    true,
                    None,
                )
                .await
            }
            Snapshot::Catalog => {
                handle_get_model_catalog(42, SESSION, &agent, &placeholder, &writer).await
            }
        }
    })
    .await;
    crate::server::state::remove_background_tool_signal(SESSION);
    reply.expect("snapshot must not wait behind the running turn")?;
    drop(writer);
    let mut bytes = Vec::new();
    peer.read_to_end(&mut bytes).await?;
    let events = serde_json::Deserializer::from_slice(&bytes)
        .into_iter::<ServerEvent>()
        .collect::<serde_json::Result<Vec<_>>>()?;
    Ok((lease.identity().clone(), events))
}

fn assert_live_credential(event: &ServerEvent) {
    let ServerEvent::History {
        id: 42,
        session_id,
        provider_name,
        provider_model,
        resolved_credential,
        provider_oauth_account_label,
        provider_oauth_email,
        ..
    } = event
    else {
        panic!("expected History, got {event:?}");
    };
    assert_eq!(session_id, SESSION);
    assert_eq!(provider_name.as_deref(), Some("serverless"));
    assert_eq!(provider_model.as_deref(), Some(MODEL));
    assert_eq!(*resolved_credential, Some(ApiKey));
    assert!(provider_oauth_account_label.is_none());
    assert!(provider_oauth_email.is_none());
}

#[tokio::test]
async fn busy_hosted_history_confirms_live_fallback_after_snapshot() -> Result<()> {
    let (turn, events) = busy_snapshot(Snapshot::History).await?;
    let [
        ServerEvent::TurnState {
            runtime_generation,
            turn_id,
            ..
        },
        history,
        ServerEvent::TurnEvent {
            identity: route_turn,
            event: route,
            ..
        },
        ServerEvent::TurnEvent {
            identity, event, ..
        },
    ] = events.as_slice()
    else {
        panic!("expected TurnState, History, scoped receipt, got {events:?}");
    };
    assert_eq!(runtime_generation, &turn.runtime_generation);
    assert_eq!(*turn_id, Some(turn.turn_id));
    assert_live_credential(history);
    assert_eq!(route_turn, &turn);
    assert!(
        matches!(route.as_ref(), ServerEvent::UpstreamProvider { provider, model: Some(model), auth_method: None }
        if provider == "openai" && model == "gpt-6.3-astra-verified")
    );
    assert_eq!(identity, &turn);
    assert!(matches!(
        event.as_ref(),
        ServerEvent::ModelChanged {
            id: 0,
            model,
            provider_name: Some(provider),
            error: None,
            resolved_credential: Some(ApiKey),
            provider_oauth_account_label: None,
            provider_oauth_email: None,
            ..
        } if model == MODEL && provider == "serverless"
    ));
    Ok(())
}

#[tokio::test]
async fn busy_hosted_catalog_uses_live_fallback_not_oauth_fork() -> Result<()> {
    let (_, events) = busy_snapshot(Snapshot::Catalog).await?;
    assert_eq!(events.len(), 1);
    assert_live_credential(&events[0]);
    Ok(())
}
