use super::*;
use crate::message::ContentBlock;
use crate::mobile_runner::LocalSessionAction::{Fork, Home, Repo};
use crate::mobile_sync::{self, MobileSyncState};
use crate::session::{Session, SessionStatus};
use std::path::Path;

const HOME_ENV: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

#[tokio::test]
#[ignore = "requires Node with node:sqlite and sibling solosystems-backend"]
async fn phone_actions_worker_daemon_sync() -> Result<()> {
    use crate::mobile_runner::run_local_once;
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
    let f = saved_source(root.path()).await?;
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
        if kind == "local_fork" {
            assert_eq!(body["messages"][0]["text"], "saved context");
        } else {
            assert_eq!(body["messages"], json!([]));
        }
    }
    worker.kill().await?;
    Ok(())
}

async fn saved_source(root: &Path) -> Result<Fixture> {
    let repo = root.join("repo");
    let cwd = repo.join("crates/mobile");
    std::fs::create_dir_all(&cwd)?;
    // Worktree markers can be pointer files. No git command is needed.
    std::fs::write(repo.join(".git"), "gitdir: isolated")?;
    mobile_sync::save_state(&MobileSyncState {
        enabled: true,
        ..Default::default()
    })?;
    let f = fixture().await;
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
    source.tool_allowlist = Some(vec!["read".into()]);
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
        if action == Fork {
            assert_eq!(session.parent_id.as_deref(), Some(f.session_id.as_str()));
            assert_eq!(visible, mobile_sync::wire_messages(&source, 0));
            assert_eq!(session.system_prompt, source.system_prompt);
            assert_eq!(session.context_cap, source.context_cap);
            assert_eq!(session.tool_allowlist, source.tool_allowlist);
            assert_eq!(session.autoreview_enabled, source.autoreview_enabled);
            assert_eq!(session.model, source.model);
        } else {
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
