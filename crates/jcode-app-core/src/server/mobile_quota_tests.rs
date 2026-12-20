//! A gateway can refuse the account before any serving receipt is published.
//! Exercise the real relay: a mock that always reports OAuth hides this case.
use super::*;
use crate::mobile_sync::{self, AUTO_ACCOUNT_ENABLED, MobileSyncState};
use crate::serverless_client::{
    SERVERLESS_GRANT_ENV, SERVERLESS_PROVIDER_ENV, SERVERLESS_RUNTIME_ENV, SERVERLESS_TENANT_ENV,
    SERVERLESS_URL_ENV, SERVERLESS_VAULT_KEYS_ENV, ServerlessGatewayProvider,
};
use crate::session::{Session, StoredReplayEventKind};
use jcode_env::EnvVarGuard;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

const MODEL: &str = "gpt-6.3-astra";
const OPT_IN: &str = "/model auto-account";
const QUOTA: &str = "turn execution or persistence failed: selected serverless account has exhausted its usage quota";
const REJECTION: &str = "selected serverless account has exhausted its usage quota";

fn relay_env(listener: &TcpListener, keys: &str) -> Result<Vec<EnvVarGuard>> {
    let env = vec![
        EnvVarGuard::set("JCODE_TEST_SESSION", "0"),
        EnvVarGuard::set(SERVERLESS_RUNTIME_ENV, "serverless"),
        EnvVarGuard::set(
            SERVERLESS_URL_ENV,
            format!("http://{}", listener.local_addr()?),
        ),
        EnvVarGuard::set(SERVERLESS_TENANT_ENV, "test"),
        EnvVarGuard::set(SERVERLESS_GRANT_ENV, "test:openai:9999999999.fixture"),
        EnvVarGuard::set(SERVERLESS_PROVIDER_ENV, "openai"),
        EnvVarGuard::set(SERVERLESS_VAULT_KEYS_ENV, keys),
        EnvVarGuard::set("JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER", "true"),
    ];
    mobile_sync::save_state(&MobileSyncState {
        enabled: true,
        ..Default::default()
    })?;
    Ok(env)
}

async fn gateway(
    listener: TcpListener,
    id: String,
    backup: String,
) -> anyhow::Result<Vec<serde_json::Value>> {
    let mut turns = Vec::new();
    let mut worker = None;
    loop {
        let mut socket = BufReader::new(listener.accept().await?.0);
        let mut line = String::new();
        socket.read_line(&mut line).await?;
        let mut len = 0;
        loop {
            let mut h = String::new();
            if socket.read_line(&mut h).await? == 0 || h == "\r\n" {
                break;
            }
            if let Some((key, value)) = h.split_once(':')
                && key.eq_ignore_ascii_case("content-length")
            {
                len = value.trim().parse()?;
            }
        }
        if line.starts_with(&format!("POST /v1/sessions/{id}/worker ")) {
            socket
                .get_mut()
                .write_all(
                    b"HTTP/1.1 101 Switching Protocols\r\n\
                Upgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n",
                )
                .await?;
            worker = Some(socket);
            continue;
        }
        let (status, body) = if line.starts_with("GET /health ") {
            let body = serde_json::json!({"capabilities": [
                "turn_context.v1", "turns.cancel.v1", "turn_controls.v1", "exact_route.v1",
                jcode_serverless::gateway::CAP_TURN_STREAM_V1,
            ]});
            ("200 OK", body.to_string())
        } else {
            assert!(
                worker.is_some() && line.starts_with(&format!("POST /v1/sessions/{id}/turn ")),
                "{line}"
            );
            let mut body = vec![0; len];
            socket.read_exact(&mut body).await?;
            let request: serde_json::Value = serde_json::from_slice(&body)?;
            let serving =
                request["context"]["route"]["api_method"] == format!("openai-oauth@{backup}");
            turns.push(request);
            if serving {
                let body = serde_json::json!({
                    "response": "continued",
                    "served_account": format!("openai:{backup}"),
                    "served_model": MODEL,
                });
                ("200 OK", body.to_string())
            } else {
                ("429 Too Many Requests", QUOTA.to_owned())
            }
        };
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.get_mut().write_all(response.as_bytes()).await?;
        if turns.len() == 3 {
            return Ok(turns);
        }
    }
}

#[tokio::test]
async fn phone_quota_rejection_respects_pin_and_recovers_after_opt_in() -> anyhow::Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut pool = crate::auth::account_pool::AccountPool::default();
    let mut login = |name: &str| -> anyhow::Result<String> {
        let label = crate::auth::codex::upsert_account_from_tokens(
            name,
            &format!("fixture-{name}"),
            "fixture-refresh",
            None,
            Some(9_999_999_999_999),
        )?;
        crate::provider::populate_account_models_for_scope(&label, vec![MODEL.into()]);
        pool.members.push(format!("openai:{label}"));
        Ok(label)
    };
    let primary = login("primary")?;
    let backup = login("backup")?;
    pool.save()?;
    let _env = relay_env(&listener, &pool.members.join(","))?;
    let mut f = fixture_with(Arc::new(ServerlessGatewayProvider::from_env()?)).await;
    let method = format!("openai-oauth@{primary}");
    f.agent
        .lock()
        .await
        .set_model(&format!("{method}:{MODEL}"))?;
    assert!(f.host.deliver(&f.session_id, OPT_IN).await.is_err());
    let server = tokio::spawn(gateway(listener, f.session_id.clone(), backup.clone()));
    for automatic in [false, true] {
        if automatic {
            use crate::server::turn_failover::pick_failover_target;
            let agent = f.agent.lock().await;
            assert!(agent.active_resolved_credential().is_none());
            assert_eq!(
                agent.session_route_api_method().as_deref(),
                Some(method.as_str())
            );
            assert!(pick_failover_target(&agent, QUOTA, &mut Default::default()).is_none());
            drop(agent);
            let before = Session::load(&f.session_id)?;
            assert!(!before.allow_account_failover);
            {
                let _off = EnvVarGuard::set("JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER", "false");
                assert!(f.host.deliver(&f.session_id, OPT_IN).await.is_err());
            }
            pool.excluded = vec![format!("openai:{primary}")];
            pool.save()?;
            assert!(f.host.deliver(&f.session_id, OPT_IN).await.is_err());
            pool.excluded.clear();
            pool.save()?;
            assert!(!Session::load(&f.session_id)?.allow_account_failover);
            f.host
                .deliver_prompt(&f.session_id, "  /model auto-account\n", vec![], true)
                .await?;
            let saved = Session::load(&f.session_id)?;
            assert!(saved.allow_account_failover);
            assert_eq!(saved.model, before.model);
            assert_eq!(saved.route_api_method, before.route_api_method);
            assert_eq!(saved.allow_model_fallback, before.allow_model_fallback);
            assert_eq!(saved.messages.len(), before.messages.len());
            assert_eq!(saved.replay_events.len(), before.replay_events.len() + 1);
            assert!(matches!(&saved.replay_events.last().unwrap().kind,
                StoredReplayEventKind::DisplayMessage { role, title: None, content }
                    if role == "system" && content == AUTO_ACCOUNT_ENABLED));
            assert!(f.host.deliver(&f.session_id, OPT_IN).await.is_err());
            assert!(f.events.try_recv().is_err());
            let agent = f.agent.lock().await;
            assert!(agent.provider_handle().automatic_account_failover());
            let pick = |error: &str| pick_failover_target(&agent, error, &mut Default::default());
            assert!(pick(&format!("hosted turn not replayable: {QUOTA}")).is_none());
            assert!(pick(&format!("hosted turn outcome unknown: {QUOTA}")).is_none());
            {
                let _off = EnvVarGuard::set("JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER", "false");
                assert!(pick(QUOTA).is_none());
            }
            for login in [&primary, &backup] {
                pool.excluded = vec![format!("openai:{login}")];
                pool.save()?;
                assert!(pick(QUOTA).is_none());
            }
            pool.excluded.clear();
            pool.save()?;
            assert!(pick(QUOTA).is_some());
            assert!(agent.active_resolved_credential().is_none());
        }
        f.host.deliver(&f.session_id, "Keep going.").await?;
        let terminal = timeout(Duration::from_secs(15), async {
            loop {
                match unwrap_test_turn_event(f.events.recv().await.unwrap()) {
                    ServerEvent::Error { message, .. } => break Some(message),
                    ServerEvent::Done { .. } => break None,
                    _ => {}
                }
            }
        })
        .await?;
        if automatic {
            assert_eq!(terminal, None);
        } else {
            assert!(
                terminal.as_deref().is_some_and(|s| s.contains(QUOTA)),
                "{terminal:?}"
            );
        }
    }
    let turns = timeout(Duration::from_secs(5), server).await???;
    for (index, (turn, account)) in turns.iter().zip([&primary, &primary, &backup]).enumerate() {
        assert_eq!(turn["prompt"], "Keep going.");
        assert_eq!(turn["context"]["route"]["model"], MODEL);
        assert_eq!(
            turn["context"]["allow_account_failover"]
                .as_bool()
                .unwrap_or_default(),
            index != 0
        );
        assert_eq!(
            turn["context"]["route"]["api_method"],
            format!("openai-oauth@{account}")
        );
    }
    let saved = transcript(&f.agent).await;
    assert_eq!(
        saved.matches("Keep going.").count(),
        2,
        "only the two explicit sends"
    );
    assert_eq!(saved.matches("continued").count(), 1);
    assert!(!saved.contains(OPT_IN));
    assert!(!saved.contains(AUTO_ACCOUNT_ENABLED));
    Ok(())
}

async fn rejected_session() -> Result<Fixture<ServerlessGatewayProvider>> {
    let f = fixture_with(Arc::new(ServerlessGatewayProvider::from_env()?)).await;
    {
        let mut agent = f.agent.lock().await;
        agent.set_model(&format!("openai-oauth@primary:{MODEL}"))?;
        agent.append_user_context_message("Keep going.", vec![])?;
        agent.persist_turn_error(REJECTION)?;
    }
    Ok(f)
}

#[tokio::test]
async fn pinned_quota_legacy_active_tail_needs_its_own_reload_marker() -> Result<()> {
    use crate::server::client_session::restored_session_was_interrupted;
    use crate::session::SessionStatus;
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let runtime = tempfile::TempDir::new()?;
    let _runtime = EnvVarGuard::set("JCODE_RUNTIME_DIR", runtime.path());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let _env = relay_env(&listener, "openai:primary")?;
    let f = fixture_with(Arc::new(ServerlessGatewayProvider::from_env()?)).await;
    let mut agent = f.agent.lock().await;
    agent.set_model(&format!("openai-oauth@primary:{MODEL}"))?;
    agent.append_user_context_message("Keep going.", vec![])?;
    // Old relays did not persist the quota rejection after this message.
    assert!(agent.session_for_history().replay_events.is_empty());
    let interrupted =
        || restored_session_was_interrupted(&f.session_id, &SessionStatus::Active, &agent);
    assert!(!interrupted());
    crate::server::write_reload_marker();
    assert!(interrupted());
    let mut marker = crate::server::recent_reload_state(Duration::from_secs(60)).unwrap();
    marker.pid = marker.pid.wrapping_add(1);
    marker.write();
    assert!(!interrupted());
    Ok(())
}

#[tokio::test]
async fn restore_does_not_resubmit_a_quota_rejected_prompt() -> Result<()> {
    use crate::server::client_session::restored_session_was_interrupted;
    use crate::session::SessionStatus;
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let _env = relay_env(&listener, "openai:primary")?;
    let f = rejected_session().await?;
    let id = &f.session_id;
    let interrupted =
        |agent: &Agent| restored_session_was_interrupted(id, &SessionStatus::Active, agent);
    assert!(!interrupted(&*f.agent.lock().await));
    f.host.deliver(id, OPT_IN).await?;
    let mut agent = f.agent.lock().await;
    assert!(!interrupted(&agent));
    agent.append_user_context_message("New request", vec![])?;
    assert!(interrupted(&agent));
    Ok(())
}

#[tokio::test]
async fn phone_quota_rejection_requires_an_idle_live_owner_and_plain_control() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let _env = relay_env(&listener, "openai:primary")?;
    let f = rejected_session().await?;
    let id = &f.session_id;
    let opt_in = || f.host.deliver(id, OPT_IN);
    let before = Session::load(id)?;
    let image = ("image/png".into(), "aGk=".into());
    assert!(
        f.host
            .deliver_images(id, OPT_IN, vec![image])
            .await
            .is_err()
    );
    let held = f.agent.lock().await;
    let queue = held.soft_interrupt_queue();
    f.host
        .soft_interrupt_queues
        .write()
        .await
        .insert(id.clone(), queue.clone());
    assert!(timeout(Duration::from_secs(1), opt_in()).await?.is_err());
    let turn = held.claim_server_turn()?;
    drop(held);
    assert!(opt_in().await.is_err(), "a turn can own an unlocked agent");
    drop(turn);
    let members = &f.host.swarm.members;
    for status in ["stopped", "thinking", "running"] {
        members.write().await.get_mut(id).unwrap().status = status.into();
        assert!(opt_in().await.is_err(), "{status}");
    }
    {
        let _held = f.agent.lock().await;
        assert!(opt_in().await.is_err());
        assert!(queue.lock().unwrap().is_empty());
        let prose = "/model auto-account is mentioned here";
        f.host.deliver(id, prose).await?;
        assert_eq!(queue.lock().unwrap().pop().unwrap().content, prose);
    }
    let mut member = members.write().await.remove(id).unwrap();
    assert!(opt_in().await.is_err());
    member.status = "failed".into();
    members.write().await.insert(id.clone(), member);
    mobile_sync::set_phone_messages_off(true)?;
    assert!(opt_in().await.is_err());
    mobile_sync::set_phone_messages_off(false)?;
    crate::storage::register_active_pid(id, std::process::id() + 1);
    assert!(opt_in().await.is_err());
    crate::storage::register_active_pid(id, std::process::id());
    crate::storage::write_session_lease(&crate::storage::SessionLease {
        session_id: id.clone(),
        epoch: 1,
        away_host: Some("PRIVATE-host".into()),
        repo_root: None,
        last_sync_snapshot: None,
        last_sync_head: None,
        updated_at: "now".into(),
    })?;
    let error = opt_in().await.unwrap_err();
    assert!(!format!("{error:#}").contains("PRIVATE"));
    // Simulate the lease being lost between admission and persistence. A
    // skipped save must not be mistaken for a successful opt-in.
    let mut moved = before.clone();
    let provider = f.agent.lock().await.provider_handle();
    assert!(
        moved
            .enable_account_failover_from_phone(provider.as_ref())
            .is_err()
    );
    assert_eq!(moved.replay_events, before.replay_events);
    assert!(!moved.allow_account_failover && !provider.automatic_account_failover());
    crate::storage::remove_session_lease(id);
    let saved = Session::load(id)?;
    assert_eq!(saved.replay_events, before.replay_events);
    assert_eq!(saved.messages.len(), before.messages.len());
    assert!(!saved.allow_account_failover);
    // Restoring the same live owner now permits the exact same command.
    opt_in().await?;
    assert!(Session::load(id)?.allow_account_failover);
    Ok(())
}

#[tokio::test]
async fn phone_quota_rejection_expires_on_newer_prompt_error_pin_or_disk_write() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let _env = relay_env(&listener, "openai:primary")?;
    let f = rejected_session().await?;
    let id = &f.session_id;
    let opt_in = || f.host.deliver(id, OPT_IN);
    let live = f.agent.lock().await.provider_handle();
    for different in [
        format!("openai-oauth@PRIVATE-login:{MODEL}"),
        "openai-oauth@primary:gpt-other".into(),
    ] {
        live.set_model(&different)?;
        let error = opt_in().await.unwrap_err();
        assert!(!format!("{error:#}").contains("PRIVATE"));
    }
    // Even re-pinning exactly the same login is a new user decision.
    f.agent
        .lock()
        .await
        .set_model(&format!("openai-oauth@primary:{MODEL}"))?;
    assert!(opt_in().await.is_err());
    f.agent.lock().await.persist_turn_error(REJECTION)?;
    f.agent
        .lock()
        .await
        .set_route_selection(&crate::provider::RouteSelection {
            model: MODEL.into(),
            api_method: "openai-oauth@primary".into(),
            runtime_key: jcode_provider_core::RuntimeKey::OpenAIOAuth,
            provider_label: "OpenAI".into(),
            detail: String::new(),
        })?;
    assert!(opt_in().await.is_err());
    for error in [
        "unrelated 429",
        "hosted turn outcome unknown",
        "hosted turn not replayable",
    ] {
        let mut agent = f.agent.lock().await;
        agent.persist_turn_error(REJECTION)?;
        agent.persist_turn_error(&format!("{error}: {REJECTION}"))?;
        drop(agent);
        assert!(opt_in().await.is_err());
    }
    {
        let mut agent = f.agent.lock().await;
        agent.persist_turn_error(REJECTION)?;
        agent.append_user_context_message("next prompt", vec![])?;
    }
    assert!(opt_in().await.is_err());
    f.agent.lock().await.persist_turn_error(REJECTION)?;
    let mut peer = Session::load(id)?;
    let mut rewound = peer.clone();
    rewound.truncate_messages(rewound.messages.len() - 1);
    assert!(
        rewound
            .enable_account_failover_from_phone(live.as_ref())
            .is_err()
    );
    peer.record_replay_display_message("system", None, "newer writer");
    peer.save_prepared()?;
    assert!(
        f.agent
            .lock()
            .await
            .session_for_split()
            .relay_storage_changed()
    );
    assert!(opt_in().await.is_err());
    assert!(!live.automatic_account_failover());
    let saved = Session::load(id)?;
    assert_eq!(saved.replay_events, peer.replay_events);
    assert!(!saved.allow_account_failover);
    assert!(f.host.sessions.remove(id).await.is_some());
    assert!(opt_in().await.is_err());
    Ok(())
}

#[tokio::test]
async fn phone_quota_rejection_failed_save_rolls_back_notice_and_provider() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let _env = relay_env(&listener, "openai:primary")?;
    let relay = ServerlessGatewayProvider::from_env()?;
    relay.set_model(&format!("openai-oauth@primary:{MODEL}"))?;
    let mut session = Session::create(None, None);
    session.initialize_provider(&relay);
    session.add_message(
        Role::User,
        vec![crate::message::ContentBlock::Text {
            text: "prompt".into(),
            cache_control: None,
        }],
    );
    session.record_replay_display_message("error", None, REJECTION);
    let before = session.replay_events.clone();
    // A directory at the fresh session's snapshot path fails even as root.
    let path = crate::session::session_path(&session.id)?;
    std::fs::create_dir_all(&path)?;
    assert!(session.enable_account_failover_from_phone(&relay).is_err());
    assert!(!session.allow_account_failover && !relay.automatic_account_failover());
    assert_eq!(session.replay_events, before);
    std::fs::remove_dir(path)?;
    session.save_prepared()?;
    assert_eq!(Session::load(&session.id)?.replay_events, before);
    session.enable_account_failover_from_phone(&relay)?;
    assert!(relay.automatic_account_failover());
    let saved = Session::load(&session.id)?;
    assert!(saved.allow_account_failover);
    assert_eq!(saved.replay_events.len(), before.len() + 1);

    // The CLI can opt in before any quota rejection and has its own UI.
    relay.set_model(&format!("openai-oauth@primary:{MODEL}"))?;
    let mut cli = Session::create(None, None);
    cli.initialize_provider(&relay);
    cli.enable_account_failover(&relay)?;
    let saved = Session::load(&cli.id)?;
    assert!(saved.allow_account_failover && saved.replay_events.is_empty());
    Ok(())
}
