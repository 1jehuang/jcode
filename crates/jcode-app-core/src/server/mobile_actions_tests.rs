use super::*;
use crate::message::ContentBlock;
use crate::mobile_runner::LocalSessionAction::{Fork, Home, Repo};
use crate::mobile_sync::{self, MobileSyncState};
use crate::session::{Session, SessionStatus};
use std::path::Path;

const HOME_ENV: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

/// Only inference is scripted. A relative read must cross the loopback
/// gateway and run in the new session's own laptop working directory.
struct ReadMarker;

#[async_trait]
impl Provider for ReadMarker {
    fn name(&self) -> &str {
        "marker-reader"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self)
    }

    async fn complete(
        &self,
        messages: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let receipt = messages
            .iter()
            .flat_map(|m| &m.content)
            .find_map(|b| match b {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } if tool_use_id == "read-marker" => Some(content),
                _ => None,
            });
        let events = if let Some(content) = receipt {
            vec![
                StreamEvent::TextDelta(content.clone()),
                StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                },
            ]
        } else {
            vec![
                StreamEvent::ToolUseStart {
                    id: "read-marker".into(),
                    name: "read".into(),
                },
                StreamEvent::ToolInputDelta(
                    r#"{"file_path":"phone-marker.txt","intent":"Read the workspace marker"}"#
                        .into(),
                ),
                StreamEvent::ToolUseEnd,
                StreamEvent::MessageEnd {
                    stop_reason: Some("tool_use".into()),
                },
            ]
        };
        Ok(Box::pin(tokio_stream::iter(events.into_iter().map(Ok))))
    }
}

#[tokio::test]
#[ignore = "requires Node with node:sqlite and sibling solosystems-backend"]
async fn phone_actions_worker_daemon_sync() -> Result<()> {
    use crate::mobile_runner::run_local_once;
    use crate::serverless_client::{
        SERVERLESS_GRANT_ENV, SERVERLESS_PROVIDER_ENV, SERVERLESS_RUNTIME_ENV,
        SERVERLESS_TENANT_ENV, SERVERLESS_URL_ENV, SERVERLESS_VAULT_KEYS_ENV,
        ServerlessGatewayProvider,
    };
    use jcode_serverless::{SecretString, TenantId, auth_proxy::TenantGrantSigner};
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, BufReader};

    let _lock = crate::storage::lock_test_env();
    let root = tempfile::tempdir()?;
    let _env = configure_test_env(&root);
    let _home = ScopedEnvVar::set(HOME_ENV, root.path());
    let _user_session = ScopedEnvVar::set("JCODE_TEST_SESSION", "0");
    let _hostname = ScopedEnvVar::set("HOSTNAME", "fixture-laptop");
    let cwd = std::env::current_dir()?;
    let repo = if cwd.join("crates/jcode-base").is_dir() {
        cwd
    } else {
        cwd.join("../..")
    };
    let backend = jcode_env::var_os("SOLOSYSTEMS_API_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| repo.join("../solosystems-backend/workers/api"));
    let mut worker = jcode_env::tokio_command("node")
        .arg(repo.join("crates/jcode-base/tests/fixtures/mobile_local_backend.mjs"))
        .arg(backend)
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut lines = BufReader::new(worker.stdout.take().unwrap()).lines();
    let ready = timeout(Duration::from_secs(15), lines.next_line())
        .await??
        .expect("worker exited");
    let port = serde_json::from_str::<Value>(&ready)?["port"]
        .as_u64()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}/v1");
    let key = format!("jck_live_{}", "a".repeat(40));
    let _key = ScopedEnvVar::set("JCODE_API_KEY", &key);
    let _base = ScopedEnvVar::set("JCODE_API_BASE", &base);
    let signer = TenantGrantSigner::new(SecretString::new("isolated-phone-fixture"));
    let tenant = TenantId::remote("phone-fixture")?;
    let grant = signer.issue(&tenant, "anthropic", 600);
    let gateway = crate::serverless_runtime::start_agent_gateway(
        "127.0.0.1:0".parse()?,
        root.path().join("gateway"),
        "http://127.0.0.1:1".into(),
        signer,
        Arc::new(|_, _| Ok(Arc::new(ReadMarker))),
    )
    .await?;
    let _gateway_env = [
        ScopedEnvVar::set(SERVERLESS_RUNTIME_ENV, "serverless"),
        ScopedEnvVar::set(SERVERLESS_URL_ENV, format!("http://{}", gateway.addr())),
        ScopedEnvVar::set(SERVERLESS_GRANT_ENV, grant.expose()),
        ScopedEnvVar::set(SERVERLESS_TENANT_ENV, tenant.as_key()),
        ScopedEnvVar::set(SERVERLESS_PROVIDER_ENV, "anthropic"),
        ScopedEnvVar::set(SERVERLESS_VAULT_KEYS_ENV, ""),
    ];
    let mut f = saved_source_with(
        root.path(),
        Arc::new(ServerlessGatewayProvider::from_env()?),
        None,
    )
    .await?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()?;
    let poll = || run_local_once(&client, &base, &key, "fixture-laptop", &f.host);
    let get = |path: String| {
        client
            .get(format!("{base}/mobile/{path}"))
            .bearer_auth(&key)
    };
    assert_eq!(mobile_sync::sync_once(&client).await?.sessions_uploaded, 1);
    {
        let _view = f
            .host
            .sessions
            .mobile_views
            .attach(
                "window-1",
                &f.session_id,
                "jcode-tui/mobile_session_close_v1",
            )
            .unwrap();
        assert!(!poll().await?);
        let row = get(format!("sessions/{}?metadata=1", f.session_id))
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        let queued = client
            .post(format!("{base}/mobile/commands"))
            .bearer_auth(&key)
            .json(&json!({"kind":"local_close", "session_id":f.session_id,
                "requested_at_ms":chrono::Utc::now().timestamp_millis(),
                "close_token":row["session"]["context"]["close_token"]}))
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        assert!(poll().await?);
        let cmd = queued["command"]["command_id"].as_str().unwrap();
        let receipt = get(format!("commands/{cmd}?receipt=1"))
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        assert_eq!(receipt["command"]["status"], "done", "{receipt}");
        assert_eq!(receipt["command"]["result_session_id"], f.session_id);
        assert!(matches!(f.events.try_recv().unwrap(),
            ServerEvent::MobileSessionCloseRequested {session_id, ..} if session_id == f.session_id));
        assert!(!poll().await?);
        assert!(f.events.try_recv().is_err());
    }
    f.host
        .swarm
        .members
        .write()
        .await
        .get_mut(&f.session_id)
        .unwrap()
        .status = "running".into();
    let busy = f.agent.lock().await;
    assert!(!poll().await?);
    for (kind, dir) in [
        ("local_repo", root.path().join("repo")),
        ("local_home", root.path().to_owned()),
        ("local_fork", root.path().join("repo/crates/mobile")),
    ] {
        let queued = client
            .post(format!("{base}/mobile/commands"))
            .bearer_auth(&key)
            .json(&json!({"kind":kind, "session_id":f.session_id}))
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        let command = queued["command"]["command_id"].as_str().unwrap();
        assert!(poll().await?);
        let receipt = get(format!("commands/{command}"))
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        let result = &receipt["command"];
        assert_eq!(result["status"], "done", "{receipt}");
        let id = result["result_session_id"].as_str().unwrap();
        assert_ne!(id, f.session_id);
        let sync = mobile_sync::sync_once(&client).await?;
        assert_eq!(sync.sessions_uploaded, 1, "{sync:?}");
        assert!(!poll().await?);
        let body = get(format!("sessions/{id}"))
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        let session = &body["session"];
        assert_eq!(session["source"], "local");
        assert_eq!(session["host"], "fixture-laptop");
        assert_eq!(session["cwd"], dir.to_str().unwrap());
        assert_eq!(session["live"], true, "{body}");
        assert_eq!(session["busy"], false);
        assert_eq!(session["context"]["session_actions"], true);
        assert_eq!(session["context"]["runtime"], "serverless");
        assert_eq!(session["context"]["execution_machine"], "fixture-laptop");
        if kind == "local_fork" {
            assert_eq!(body["messages"][0]["text"], "saved context");
        } else {
            assert_eq!(body["messages"], json!([]));
        }
        assert_eq!(mobile_sync::sync_once(&client).await?.sessions_uploaded, 0);
        let marker = format!("marker-{kind}");
        std::fs::write(dir.join("phone-marker.txt"), &marker)?;
        client
            .post(format!("{base}/mobile/commands"))
            .bearer_auth(&key)
            .json(&json!({"kind":"message", "session_id":id, "text":"read the marker"}))
            .send()
            .await?
            .error_for_status()?;
        assert!(poll().await?);
        // Wait for the real turn to finish, but do not force a save. The
        // ordinary persistence path must publish the first visible message.
        let child = f.host.sessions.read().await[id].clone();
        drop(timeout(Duration::from_secs(20), child.lock()).await?);
        assert_eq!(
            f.host.swarm.members.read().await[id].status,
            "ready",
            "{kind} first turn failed: {:?}",
            Session::load(id)?.replay_events.last()
        );
        let sync = mobile_sync::sync_once(&client).await?;
        assert_eq!(sync.sessions_uploaded, 1, "{sync:?}");
        let after = get(format!("sessions/{id}"))
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        let messages = after["messages"].as_array().unwrap();
        let first = body["messages"].as_array().unwrap().len();
        assert_eq!(messages[first]["text"], "read the marker", "{after}");
        assert!(
            messages.iter().any(|m| m["role"] == "assistant"
                && m["text"].as_str().is_some_and(|s| s.contains(&marker))),
            "{after}"
        );
        crate::tool::remote_exec::unregister_session_worker(&tenant.session_key(id)).await;
    }
    assert!(busy.soft_interrupt_queue().lock().unwrap().is_empty());
    worker.kill().await?;
    Ok(())
}

async fn saved_source(root: &Path) -> Result<Fixture> {
    // Client tool restrictions are only supported by providers whose tool
    // loop runs in this process. Exercise their inheritance on a local fork.
    saved_source_with(
        root,
        Arc::new(StreamingMockProvider::default()),
        Some(vec!["read".into()]),
    )
    .await
}

async fn saved_source_with<P: Provider + 'static>(
    root: &Path,
    provider: Arc<P>,
    tool_allowlist: Option<Vec<String>>,
) -> Result<Fixture<P>> {
    let repo = root.join("repo");
    let cwd = repo.join("crates/mobile");
    std::fs::create_dir_all(&cwd)?;
    // Worktree markers can be pointer files. No git command is needed.
    std::fs::write(repo.join(".git"), "gitdir: isolated")?;
    mobile_sync::save_state(&MobileSyncState {
        enabled: true,
        ..Default::default()
    })?;
    let f = fixture_with(provider).await;
    {
        let mut agent = f.agent.lock().await;
        agent.set_working_dir(cwd.to_str().unwrap());
        agent.persist_session_now()?;
    }
    f.host
        .swarm
        .members
        .write()
        .await
        .get_mut(&f.session_id)
        .unwrap()
        .working_dir = Some(cwd);
    // Deliberately distinguish the saved snapshot from the running agent.
    let mut source = Session::load(&f.session_id)?;
    source.system_prompt = Some("original prompt".into());
    source.context_cap = Some(48_000);
    source.tool_allowlist = tool_allowlist;
    source.autoreview_enabled = Some(false);
    source.add_message(
        Role::User,
        vec![ContentBlock::Text {
            text: "saved context".into(),
            cache_control: None,
        }],
    );
    source.save()?;
    Ok(f)
}

#[tokio::test]
async fn phone_actions_create_independent_idle_sessions_even_from_a_busy_agent() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let root = tempfile::tempdir()?;
    let _env = configure_test_env(&root);
    let _home = ScopedEnvVar::set(HOME_ENV, root.path());
    let _user_session = ScopedEnvVar::set("JCODE_TEST_SESSION", "0");
    let mut f = saved_source(root.path()).await?;
    let source = Session::load(&f.session_id)?;
    f.host
        .swarm
        .members
        .write()
        .await
        .get_mut(&f.session_id)
        .unwrap()
        .status = "running".into();
    let busy = f.agent.lock().await;
    f.provider.queue_response(vec![
        StreamEvent::TextDelta("reply to first actual prompt".into()),
        StreamEvent::MessageEnd { stop_reason: None },
    ]);
    let actions = f.host.session_actions().unwrap();
    let mut ids = Vec::new();
    for (action, dir) in [
        (Repo, root.path().join("repo")),
        (Home, root.path().to_path_buf()),
        (Fork, root.path().join("repo/crates/mobile")),
    ] {
        let id = timeout(
            Duration::from_secs(5),
            actions.create(&f.session_id, action),
        )
        .await??;
        assert_ne!(id, f.session_id);
        assert!(!ids.contains(&id));
        let session = Session::load(&id)?;
        assert!(session.created_from_phone && !session.is_debug);
        assert_eq!(session.status, SessionStatus::Active);
        assert_eq!(session.working_dir.as_deref(), dir.to_str());
        let visible = mobile_sync::wire_messages(&session, 0);
        let fresh = actions.fresh_session(&id, "desk").await;
        if action == Fork {
            assert!(fresh.is_none());
            assert_eq!(session.parent_id.as_deref(), Some(f.session_id.as_str()));
            assert_eq!(visible, mobile_sync::wire_messages(&source, 0));
            assert_eq!(session.system_prompt, source.system_prompt);
            assert_eq!(session.context_cap, source.context_cap);
            assert_eq!(session.tool_allowlist, source.tool_allowlist);
            assert_eq!(session.autoreview_enabled, source.autoreview_enabled);
            assert_eq!(session.model, source.model);
        } else {
            let fresh = fresh.expect("ready child with only the hidden session context");
            assert_eq!(fresh.cwd, dir.to_str().unwrap());
            let context = serde_json::to_value(fresh.context)?;
            assert_eq!(context["runtime"], "local");
            assert_eq!(context["execution_machine"], "desk");
            assert_eq!(context["repo"].as_str(), (action == Repo).then_some("repo"));
            assert!(session.parent_id.is_none() && visible.is_empty());
            assert!(session.system_prompt.is_none());
        }
        assert!(f.host.live_sessions().await.contains(&LiveSession {
            session_id: id.clone(),
            busy: false
        }));
        let members = f.host.swarm.members.read().await;
        let member = &members[&id];
        assert_eq!(member.working_dir.as_ref(), Some(&dir));
        assert_eq!(member.status, "ready");
        assert!(member.is_headless && member.report_back_to_session_id.is_none());
        assert!(member.event_txs.is_empty());
        drop(members);
        assert!(f.host.soft_interrupt_queues.read().await.contains_key(&id));
        ids.push(id);
    }
    assert!(
        f.events.try_recv().is_err(),
        "the source window stays untouched"
    );
    assert_eq!(
        f.provider.responses.lock().unwrap().len(),
        1,
        "creation did not call the model"
    );
    assert!(busy.soft_interrupt_queue().lock().unwrap().is_empty());
    drop(busy);
    f.host.deliver(&ids[0], "first actual prompt").await?;
    let child = f.host.sessions.read().await[&ids[0]].clone();
    assert!(
        transcript(&child)
            .await
            .contains("reply to first actual prompt")
    );
    assert!(actions.fresh_session(&ids[0], "desk").await.is_none());
    assert_eq!(
        mobile_sync::wire_messages(&Session::load(&f.session_id)?, 0),
        mobile_sync::wire_messages(&source, 0)
    );
    assert!(f.events.try_recv().is_err());
    // A newer live directory takes precedence over the saved snapshot and
    // member cache. With no .git above it, stay in that directory.
    let plain = root.path().join("plain");
    std::fs::create_dir(&plain)?;
    f.agent
        .lock()
        .await
        .set_working_dir(plain.to_str().unwrap());
    let id = actions.create(&f.session_id, Repo).await?;
    assert_eq!(Session::load(&id)?.working_dir.as_deref(), plain.to_str());
    Ok(())
}

#[tokio::test]
async fn phone_actions_fresh_session_requires_durable_idle_owned_child_in_cap() -> Result<()> {
    use crate::mobile_runner::MAX_REPORTED_SESSIONS;
    use crate::server::session_manager::SessionManager;
    use crate::serverless_client::{
        SERVERLESS_GRANT_ENV, SERVERLESS_PROVIDER_ENV, SERVERLESS_TENANT_ENV, SERVERLESS_URL_ENV,
        SERVERLESS_VAULT_KEYS_ENV, ServerlessGatewayProvider,
    };
    let _lock = crate::storage::lock_test_env();
    let root = tempfile::tempdir()?;
    let _env = configure_test_env(&root);
    let _user_session = ScopedEnvVar::set("JCODE_TEST_SESSION", "0");
    let _gateway = [
        ScopedEnvVar::set(SERVERLESS_URL_ENV, "http://127.0.0.1:1"),
        ScopedEnvVar::set(SERVERLESS_TENANT_ENV, "presence"),
        ScopedEnvVar::set(
            SERVERLESS_GRANT_ENV,
            "presence:anthropic:4102444800.fixture",
        ),
        ScopedEnvVar::set(SERVERLESS_PROVIDER_ENV, "anthropic"),
        ScopedEnvVar::set(SERVERLESS_VAULT_KEYS_ENV, ""),
    ];
    let mut f = saved_source_with(
        root.path(),
        Arc::new(ServerlessGatewayProvider::from_env()?),
        None,
    )
    .await?;
    let actions = f.host.session_actions().unwrap();
    let id = actions.create(&f.session_id, Repo).await?;
    let fresh = || actions.fresh_session(&id, "desk");
    let context = serde_json::to_value(fresh().await.unwrap().context)?;
    assert_eq!(context["runtime"], "serverless");
    assert_eq!(context["execution_machine"], "desk");
    let child = f.host.sessions.read().await[&id].clone();
    let locked = child.lock().await;
    assert!(fresh().await.is_none());
    drop(locked);
    f.host
        .swarm
        .members
        .write()
        .await
        .get_mut(&id)
        .unwrap()
        .status = "running".into();
    assert!(fresh().await.is_none());
    f.host
        .swarm
        .members
        .write()
        .await
        .get_mut(&id)
        .unwrap()
        .status = "ready".into();
    crate::storage::register_active_pid(&id, std::process::id() + 1);
    assert!(fresh().await.is_none());
    crate::storage::register_active_pid(&id, std::process::id());
    assert!(fresh().await.is_some());

    // Simulate additional registrations during setup without building 90
    // agents. The original child and its member remain ready and unchanged.
    let mut entries: HashMap<_, _> = (0..MAX_REPORTED_SESSIONS)
        .map(|n| (format!("other_{n}"), f.agent.clone()))
        .collect();
    entries.insert(id.clone(), child);
    let original = std::mem::replace(
        &mut f.host.sessions,
        Arc::new(SessionManager::from_agents(entries)),
    );
    assert!(
        f.host
            .session_actions()
            .unwrap()
            .fresh_session(&id, "desk")
            .await
            .is_none()
    );
    f.host.sessions = original;
    std::fs::remove_file(crate::session::session_path(&id)?)?;
    assert!(
        f.host
            .session_actions()
            .unwrap()
            .fresh_session(&id, "desk")
            .await
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn phone_actions_refuse_opt_out_closed_or_foreign_sources_and_missing_forks() -> Result<()> {
    let _lock = crate::storage::lock_test_env();
    let root = tempfile::tempdir()?;
    let _env = configure_test_env(&root);
    let _user_session = ScopedEnvVar::set("JCODE_TEST_SESSION", "0");
    let f = saved_source(root.path()).await?;
    let actions = f.host.session_actions().unwrap();
    mobile_sync::set_phone_messages_off(true)?;
    assert!(actions.create(&f.session_id, Home).await.is_err());
    mobile_sync::set_phone_messages_off(false)?;
    assert!(actions.create("session_unreported", Repo).await.is_err());
    crate::storage::register_active_pid(&f.session_id, std::process::id() + 1);
    assert!(actions.create(&f.session_id, Home).await.is_err());
    crate::storage::register_active_pid(&f.session_id, std::process::id());
    crate::storage::write_session_lease(&crate::storage::SessionLease {
        session_id: f.session_id.clone(),
        epoch: 1,
        away_host: Some("private-host".into()),
        repo_root: None,
        last_sync_snapshot: None,
        last_sync_head: None,
        updated_at: "now".into(),
    })?;
    let busy = f.agent.lock().await;
    let error = actions.create(&f.session_id, Fork).await.unwrap_err();
    assert!(!format!("{error:#}").contains("private-host"));
    drop(busy);
    crate::storage::remove_session_lease(&f.session_id);
    std::fs::remove_file(crate::session::session_path(&f.session_id)?)?;
    assert!(actions.create(&f.session_id, Fork).await.is_err());
    f.host.swarm.members.write().await.remove(&f.session_id);
    assert!(actions.create(&f.session_id, Home).await.is_err());
    assert_eq!(f.host.sessions.read().await.len(), 1);
    Ok(())
}
