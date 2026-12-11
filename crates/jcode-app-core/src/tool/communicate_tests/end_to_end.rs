#[tokio::test]
async fn communicate_list_and_await_members_work_end_to_end() {
    let _env_lock = crate::storage::lock_test_env();
    let runtime_dir = tempfile::TempDir::new().expect("runtime tempdir");
    let repo_dir = std::env::current_dir().expect("repo cwd");
    let socket_path = runtime_dir.path().join("jcode.sock");
    let _runtime = EnvGuard::set("JCODE_RUNTIME_DIR", runtime_dir.path());
    // Keep the developer's real config (agents.swarm_model, providers) out of spawns.
    let _home = EnvGuard::set("JCODE_HOME", runtime_dir.path());
    let _socket = EnvGuard::set("JCODE_SOCKET", &socket_path);
    let _debug = EnvGuard::set("JCODE_DEBUG_CONTROL", "1");
    // Independently created root sessions own separate swarms (83dbc36dc);
    // opt both clients into one shared swarm explicitly.
    let _swarm = EnvGuard::set("JCODE_SWARM_ID", "communicate-e2e-shared-swarm");

    let provider: Arc<dyn Provider> = Arc::new(DelayedTestProvider {
        delay: Duration::from_millis(300),
    });
    let server = Arc::new(Server::new(provider));
    let mut server_task = {
        let server = Arc::clone(&server);
        tokio::spawn(async move { server.run().await })
    };

    let socket_path = runtime_dir.path().join("jcode.sock");
    wait_for_server_socket(&socket_path, &mut server_task)
        .await
        .expect("server socket should be ready");

    let mut watcher = RawClient::connect(&socket_path)
        .await
        .expect("watcher should connect");
    let mut peer = RawClient::connect(&socket_path)
        .await
        .expect("peer should connect");
    watcher
        .subscribe(&repo_dir)
        .await
        .expect("watcher subscribe");
    peer.subscribe(&repo_dir).await.expect("peer subscribe");

    let watcher_session = watcher.session_id().await.expect("watcher session id");
    let peer_session = peer.session_id().await.expect("peer session id");

    let tool = CommunicateTool::new();
    let ctx = test_ctx(&watcher_session, &repo_dir);

    let list_output = tool
        .execute(json!({"action": "list"}), ctx.clone())
        .await
        .expect("communicate list should succeed");
    assert!(
        list_output.output.contains("Status: ready"),
        "expected communicate list to render member status, got: {}",
        list_output.output
    );

    let peer_message_id = peer
        .send_message("Reply with a short acknowledgement.")
        .await
        .expect("peer message request should send");

    let running_members =
        wait_for_member_status(&mut watcher, &watcher_session, &peer_session, "running")
            .await
            .expect("peer should enter running state");
    let running_peer = running_members
        .iter()
        .find(|member| member.session_id == peer_session)
        .expect("peer should be listed while running");
    assert_eq!(running_peer.status.as_deref(), Some("running"));

    // Legacy background=false input is upgraded to a durable asynchronous wait.
    let await_output = tokio::time::timeout(
        Duration::from_secs(5),
        tool.execute(
            json!({
                "action": "await_members",
                "session_ids": [peer_session.clone()],
                "timeout_minutes": 1,
                "background": false
            }),
            ctx.clone(),
        ),
    )
    .await
    .expect("legacy blocking request should return promptly")
    .expect("await_members should start");
    assert!(
        await_output.output.contains("no longer supported")
            && await_output.output.contains("asynchronously"),
        "expected compatibility hand-off output, got: {}",
        await_output.output
    );

    peer.wait_for_done(peer_message_id)
        .await
        .expect("peer message should finish");

    let event = watcher
        .read_until(Duration::from_secs(5), |event| {
            matches!(
                event,
                ServerEvent::Notification {
                    notification_type: NotificationType::Message { scope: Some(scope), .. },
                    ..
                } if scope == "swarm_await"
            )
        })
        .await
        .expect("upgraded asynchronous wait should notify on completion");
    let ServerEvent::Notification { message, .. } = event else {
        panic!("expected swarm_await notification, got: {event:?}");
    };
    assert!(
        message.contains("(ready)"),
        "expected await_members to treat ready as done, got: {}",
        message
    );

    let ready_members =
        wait_for_member_status(&mut watcher, &watcher_session, &peer_session, "ready")
            .await
            .expect("peer should return to ready state");
    let ready_peer = ready_members
        .iter()
        .find(|member| member.session_id == peer_session)
        .expect("peer should still be listed when ready");
    assert_eq!(ready_peer.status.as_deref(), Some("ready"));

    server_task.abort();
}

#[tokio::test]
async fn communicate_await_members_background_returns_immediately_and_notifies() {
    let _env_lock = crate::storage::lock_test_env();
    let runtime_dir = tempfile::TempDir::new().expect("runtime tempdir");
    let repo_dir = std::env::current_dir().expect("repo cwd");
    let socket_path = runtime_dir.path().join("jcode.sock");
    let _runtime = EnvGuard::set("JCODE_RUNTIME_DIR", runtime_dir.path());
    // Keep the developer's real config (agents.swarm_model, providers) out of spawns.
    let _home = EnvGuard::set("JCODE_HOME", runtime_dir.path());
    let _socket = EnvGuard::set("JCODE_SOCKET", &socket_path);
    let _debug = EnvGuard::set("JCODE_DEBUG_CONTROL", "1");
    // Independently created root sessions own separate swarms (83dbc36dc);
    // opt both clients into one shared swarm explicitly.
    let _swarm = EnvGuard::set("JCODE_SWARM_ID", "communicate-e2e-shared-swarm");

    let provider: Arc<dyn Provider> = Arc::new(DelayedTestProvider {
        delay: Duration::from_millis(300),
    });
    let server = Arc::new(Server::new(provider));
    let mut server_task = {
        let server = Arc::clone(&server);
        tokio::spawn(async move { server.run().await })
    };

    let socket_path = runtime_dir.path().join("jcode.sock");
    wait_for_server_socket(&socket_path, &mut server_task)
        .await
        .expect("server socket should be ready");

    let mut watcher = RawClient::connect(&socket_path)
        .await
        .expect("watcher should connect");
    let mut peer = RawClient::connect(&socket_path)
        .await
        .expect("peer should connect");
    watcher
        .subscribe(&repo_dir)
        .await
        .expect("watcher subscribe");
    peer.subscribe(&repo_dir).await.expect("peer subscribe");

    let watcher_session = watcher.session_id().await.expect("watcher session id");
    let peer_session = peer.session_id().await.expect("peer session id");

    let tool = CommunicateTool::new();
    let ctx = test_ctx(&watcher_session, &repo_dir);

    // Put the peer into a running state so the await actually has to wait.
    let peer_message_id = peer
        .send_message("Reply with a short acknowledgement.")
        .await
        .expect("peer message request should send");
    wait_for_member_status(&mut watcher, &watcher_session, &peer_session, "running")
        .await
        .expect("peer should enter running state");

    // Background await (the default) must return promptly with a hand-off
    // message instead of blocking until the peer finishes.
    let await_output = tokio::time::timeout(
        Duration::from_secs(5),
        tool.execute(
            json!({
                "action": "await_members",
                "session_ids": [peer_session.clone()],
                "timeout_minutes": 1
            }),
            ctx.clone(),
        ),
    )
    .await
    .expect("background await should return promptly")
    .expect("await_members should succeed");
    assert!(
        await_output.output.contains("background"),
        "expected background hand-off message, got: {}",
        await_output.output
    );

    peer.wait_for_done(peer_message_id)
        .await
        .expect("peer message should finish");

    // The backgrounded watcher should deliver a swarm-await notification to the
    // requesting (watcher) session once the peer reaches ready.
    let event = watcher
        .read_until(Duration::from_secs(5), |event| {
            matches!(
                event,
                ServerEvent::Notification {
                    notification_type: NotificationType::Message { scope: Some(scope), .. },
                    ..
                } if scope == "swarm_await"
            )
        })
        .await
        .expect("background await should deliver a swarm_await notification");
    let ServerEvent::Notification { message, .. } = event else {
        panic!("expected swarm_await notification, got: {event:?}");
    };
    assert!(
        message.contains("Swarm await finished"),
        "expected swarm await completion body, got: {}",
        message
    );

    server_task.abort();
}

#[tokio::test]
async fn communicate_status_returns_busy_snapshot_for_running_member() {
    let _env_lock = crate::storage::lock_test_env();
    let runtime_dir = tempfile::TempDir::new().expect("runtime tempdir");
    let repo_dir = std::env::current_dir().expect("repo cwd");
    let socket_path = runtime_dir.path().join("jcode.sock");
    let _runtime = EnvGuard::set("JCODE_RUNTIME_DIR", runtime_dir.path());
    // Keep the developer's real config (agents.swarm_model, providers) out of spawns.
    let _home = EnvGuard::set("JCODE_HOME", runtime_dir.path());
    let _socket = EnvGuard::set("JCODE_SOCKET", &socket_path);
    let _debug = EnvGuard::set("JCODE_DEBUG_CONTROL", "1");
    // Independently created root sessions own separate swarms (83dbc36dc);
    // opt both clients into one shared swarm explicitly.
    let _swarm = EnvGuard::set("JCODE_SWARM_ID", "communicate-e2e-shared-swarm");

    let provider: Arc<dyn Provider> = Arc::new(DelayedTestProvider {
        delay: Duration::from_millis(300),
    });
    let server = Arc::new(Server::new(provider));
    let mut server_task = {
        let server = Arc::clone(&server);
        tokio::spawn(async move { server.run().await })
    };

    wait_for_server_socket(&socket_path, &mut server_task)
        .await
        .expect("server socket should be ready");

    let mut watcher = RawClient::connect(&socket_path)
        .await
        .expect("watcher should connect");
    let mut peer = RawClient::connect(&socket_path)
        .await
        .expect("peer should connect");
    watcher
        .subscribe(&repo_dir)
        .await
        .expect("watcher subscribe");
    peer.subscribe(&repo_dir).await.expect("peer subscribe");

    let watcher_session = watcher.session_id().await.expect("watcher session id");
    let peer_session = peer.session_id().await.expect("peer session id");
    let tool = CommunicateTool::new();
    let ctx = test_ctx(&watcher_session, &repo_dir);

    let peer_message_id = peer
        .send_message("Reply with a short acknowledgement.")
        .await
        .expect("peer message request should send");

    wait_for_member_status(&mut watcher, &watcher_session, &peer_session, "running")
        .await
        .expect("peer should enter running state");

    let snapshot = watcher
        .comm_status(&watcher_session, &peer_session)
        .await
        .expect("comm_status should succeed while peer is busy");
    assert_eq!(snapshot.session_id, peer_session);
    assert_eq!(snapshot.status.as_deref(), Some("running"));
    assert!(
        snapshot
            .activity
            .as_ref()
            .is_some_and(|activity| activity.is_processing)
    );

    let output = tool
        .execute(
            json!({
                "action": "status",
                "target_session": peer_session.clone()
            }),
            ctx,
        )
        .await
        .expect("status action should succeed");
    assert!(output.output.contains("Lifecycle: running"));
    assert!(output.output.contains("Activity: busy"));

    peer.wait_for_done(peer_message_id)
        .await
        .expect("peer message should finish");

    server_task.abort();
}

#[tokio::test]
async fn communicate_spawn_reports_completion_back_to_spawner() {
    let _env_lock = crate::storage::lock_test_env();
    let runtime_dir = tempfile::TempDir::new().expect("runtime tempdir");
    let repo_dir = std::env::current_dir().expect("repo cwd");
    let socket_path = runtime_dir.path().join("jcode.sock");
    let _runtime = EnvGuard::set("JCODE_RUNTIME_DIR", runtime_dir.path());
    // Keep the developer's real config (agents.swarm_model, providers) out of spawns.
    let _home = EnvGuard::set("JCODE_HOME", runtime_dir.path());
    let _socket = EnvGuard::set("JCODE_SOCKET", &socket_path);
    let _debug = EnvGuard::set("JCODE_DEBUG_CONTROL", "1");

    let provider: Arc<dyn Provider> = Arc::new(DelayedTestProvider {
        delay: Duration::from_millis(100),
    });
    let server = Arc::new(Server::new(provider));
    let mut server_task = {
        let server = Arc::clone(&server);
        tokio::spawn(async move { server.run().await })
    };

    let socket_path = runtime_dir.path().join("jcode.sock");
    wait_for_server_socket(&socket_path, &mut server_task)
        .await
        .expect("server socket should be ready");

    let mut watcher = RawClient::connect(&socket_path)
        .await
        .expect("watcher should connect");
    watcher
        .subscribe(&repo_dir)
        .await
        .expect("watcher subscribe");

    let watcher_session = watcher.session_id().await.expect("watcher session id");
    let tool = CommunicateTool::new();
    let ctx = test_ctx(&watcher_session, &repo_dir);

    let spawn_output = tool
        .execute(
            json!({
                "action": "spawn",
                "label": "report-back worker",
                "prompt": "Reply with exactly AUTH_TEST_OK and nothing else."
            }),
            ctx,
        )
        .await
        .expect("spawn with prompt should succeed");
    let spawned_session = spawn_output
        .output
        .strip_prefix("Spawned new agent: ")
        .and_then(|text| text.lines().next())
        .expect("spawn output should include session id")
        .trim()
        .to_string();

    watcher
        .read_until(Duration::from_secs(15), |event| {
            matches!(
                event,
                ServerEvent::Notification {
                    from_session,
                    notification_type: crate::protocol::NotificationType::Message {
                        scope: Some(scope),
                        channel: None,
                        tldr: None,
                    },
                    message,
                    ..
                } if from_session == &spawned_session
                    && scope == "swarm"
                    && message.contains("finished their work and is ready for more")
            )
        })
        .await
        .expect("spawner should receive completion report-back notification");

    server_task.abort();
}

struct ManualSubagentProvider(std::sync::Mutex<String>);

#[async_trait]
impl Provider for ManualSubagentProvider {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        system: &str,
        resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        DelayedTestProvider {
            delay: Duration::from_millis(100),
        }
        .complete(messages, tools, system, resume_session_id)
        .await
    }

    fn name(&self) -> &str {
        "test"
    }
    fn model(&self) -> String {
        self.0.lock().unwrap().clone()
    }
    fn set_model(&self, model: &str) -> Result<()> {
        *self.0.lock().unwrap() = model.to_string();
        Ok(())
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self(std::sync::Mutex::new(self.model())))
    }
}

async fn manual_subagent_result(
    client: &mut RawClient,
    request_id: u64,
) -> (String, Option<String>) {
    let event = client
        .read_until(
            Duration::from_secs(10),
            |event| matches!(event, ServerEvent::ToolDone { name, .. } if name == "subagent"),
        )
        .await
        .expect("manual subagent tool result");
    let ServerEvent::ToolDone { output, error, .. } = event else {
        unreachable!()
    };
    client
        .wait_for_done(request_id)
        .await
        .expect("manual request done");
    (output, error)
}

#[tokio::test]
async fn manual_subagent_command_spawns_and_continue_wakes_the_same_worker() {
    let _env_lock = crate::storage::lock_test_env();
    let runtime_dir = tempfile::TempDir::new().unwrap();
    let repo_dir = std::env::current_dir().unwrap();
    let socket_path = runtime_dir.path().join("manual.sock");
    let _runtime = EnvGuard::set("JCODE_RUNTIME_DIR", runtime_dir.path());
    let _home = EnvGuard::set("JCODE_HOME", runtime_dir.path());
    let _tmp = EnvGuard::set("TMPDIR", runtime_dir.path());
    let _test = EnvGuard::set("JCODE_TEST_SESSION", "1");
    let _socket = EnvGuard::set("JCODE_SOCKET", &socket_path);
    let _swarm = EnvGuard::remove("JCODE_SWARM_ID");
    let config_path = runtime_dir.path().join("config.toml");
    std::fs::write(&config_path, "[agents]\nswarm_spawn_mode = 'headless'\n").unwrap();
    crate::config::invalidate_config_cache();
    let server = Arc::new(Server::new(Arc::new(ManualSubagentProvider(
        std::sync::Mutex::new("manual-parent".into()),
    ))));
    let mut server_task = tokio::spawn(async move { server.run().await });
    wait_for_server_socket(&socket_path, &mut server_task)
        .await
        .unwrap();
    let mut client = RawClient::connect(&socket_path).await.unwrap();
    client.subscribe(&repo_dir).await.unwrap();
    let parent = client.session_id().await.unwrap();
    client
        .send_request(Request::SetSubagentModel {
            id: 90,
            model: Some("manual-pinned".into()),
        })
        .await
        .unwrap();
    client.wait_for_done(90).await.unwrap();

    let mut existing_worker = String::new();
    for (id, model, expected_model) in [
        (100, None, "manual-pinned"),
        (102, Some("manual-selected".to_string()), "manual-selected"),
    ] {
        if model.is_some() {
            std::fs::write(&config_path, "[agents]\nswarm_spawn_mode = 'headless'\nswarm_model_selection = true\nswarm_model_allowlist = ['manual-selected']\n").unwrap();
            crate::config::invalidate_config_cache();
        } else {
            assert!(!crate::config::config().agents.swarm_model_selection);
        }
        client
            .send_request(Request::RunSubagent {
                id,
                prompt: "Review these changes".into(),
                subagent_type: "general".into(),
                model,
                session_id: None,
            })
            .await
            .unwrap();
        let (output, error) = manual_subagent_result(&mut client, id).await;
        assert!(error.is_none(), "{output}");
        let worker = output
            .strip_prefix("Spawned new agent: ")
            .and_then(|text| text.lines().next())
            .unwrap()
            .to_string();
        let members = wait_for_member_status(&mut client, &parent, &worker, "ready")
            .await
            .unwrap();
        let member = members
            .iter()
            .find(|member| member.session_id == worker)
            .unwrap();
        assert_eq!(
            member.report_back_to_session_id.as_deref(),
            Some(parent.as_str())
        );
        existing_worker = worker.clone();
        let before = crate::session::Session::load(&worker).unwrap();
        assert_eq!(before.model.as_deref(), Some(expected_model));

        client
            .send_request(Request::RunSubagent {
                id: id + 1,
                prompt: "Also inspect the tests".into(),
                subagent_type: "general-purpose".into(),
                model: Some("unapproved-model-must-not-replace-worker".into()),
                session_id: Some(worker.clone()),
            })
            .await
            .unwrap();
        let (output, error) = manual_subagent_result(&mut client, id + 1).await;
        assert!(error.is_none(), "{output}");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let after = crate::session::Session::load(&worker).unwrap();
            if after.messages.len() > before.messages.len() {
                assert_eq!(after.model, before.model);
                assert_eq!(after.provider_key, before.provider_key);
                assert_eq!(after.parent_id.as_deref(), Some(parent.as_str()));
                assert!(
                    after.messages.iter().any(|message| message
                        .content_preview()
                        .contains("Also inspect the tests"))
                );
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "continuation did not wake worker"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let after = wait_for_member_status(&mut client, &parent, &worker, "ready")
            .await
            .unwrap();
        assert_eq!(
            after.len(),
            members.len(),
            "continuation must not spawn another worker"
        );
    }

    for (id, kind, model, expected) in [
        (110, "reviewer", None, "Unsupported subagent type"),
        (
            111,
            "general",
            Some("unapproved-model".to_string()),
            "swarm_model_allowlist",
        ),
    ] {
        let before = client.comm_list(&parent).await.unwrap().len();
        client
            .send_request(Request::RunSubagent {
                id,
                prompt: "Review these changes".into(),
                subagent_type: kind.into(),
                model,
                session_id: None,
            })
            .await
            .unwrap();
        let (output, error) = manual_subagent_result(&mut client, id).await;
        assert!(error.is_some() && output.contains(expected), "{output}");
        assert_eq!(client.comm_list(&parent).await.unwrap().len(), before);
    }
    let mut outsider = RawClient::connect(&socket_path).await.unwrap();
    outsider.subscribe(&repo_dir).await.unwrap();
    let outsider_id = outsider.session_id().await.unwrap();
    let before = outsider.comm_list(&outsider_id).await.unwrap().len();
    outsider
        .send_request(Request::RunSubagent {
            id: 120,
            prompt: "Cannot reach another swarm".into(),
            subagent_type: "general".into(),
            model: None,
            session_id: Some(existing_worker),
        })
        .await
        .unwrap();
    let (_, error) = manual_subagent_result(&mut outsider, 120).await;
    assert!(
        error.is_some(),
        "continuation must retain swarm relationship scope"
    );
    assert_eq!(
        outsider.comm_list(&outsider_id).await.unwrap().len(),
        before
    );
    server_task.abort();
    let _ = server_task.await;
}

#[tokio::test]
async fn communicate_spawn_with_seeded_lane_and_summary_work_end_to_end() {
    let _env_lock = crate::storage::lock_test_env();
    let runtime_dir = tempfile::TempDir::new().expect("runtime tempdir");
    let repo_dir = std::env::current_dir().expect("repo cwd");
    let socket_path = runtime_dir.path().join("jcode.sock");
    let _runtime = EnvGuard::set("JCODE_RUNTIME_DIR", runtime_dir.path());
    // Keep the developer's real config (agents.swarm_model, providers) out of spawns.
    let _home = EnvGuard::set("JCODE_HOME", runtime_dir.path());
    let _socket = EnvGuard::set("JCODE_SOCKET", &socket_path);
    let _debug = EnvGuard::set("JCODE_DEBUG_CONTROL", "1");

    let provider: Arc<dyn Provider> = Arc::new(DelayedTestProvider {
        delay: Duration::from_millis(100),
    });
    let server = Arc::new(Server::new(provider));
    let mut server_task = {
        let server = Arc::clone(&server);
        tokio::spawn(async move { server.run().await })
    };

    let socket_path = runtime_dir.path().join("jcode.sock");
    wait_for_server_socket(&socket_path, &mut server_task)
        .await
        .expect("server socket should be ready");

    let mut watcher = RawClient::connect(&socket_path)
        .await
        .expect("watcher should connect");
    watcher
        .subscribe(&repo_dir)
        .await
        .expect("watcher subscribe");

    let watcher_session = watcher.session_id().await.expect("watcher session id");
    let tool = CommunicateTool::new();
    let ctx = test_ctx(&watcher_session, &repo_dir);

    let spawn_output = tool
        .execute(
            json!({
                "action": "spawn",
                "label": "summary worker"
            }),
            ctx.clone(),
        )
        .await
        .expect("spawn with prompt should succeed");
    let spawned_session = spawn_output
        .output
        .strip_prefix("Spawned new agent: ")
        .and_then(|text| text.lines().next())
        .expect("spawn output should include session id")
        .trim()
        .to_string();
    assert!(
        !spawned_session.is_empty(),
        "spawned session id should not be empty"
    );

    let seeded = crate::todo::load_todos(&spawned_session)
        .expect("worker todo list must exist when spawn returns");
    assert!(!seeded.is_empty());
    assert!(
        seeded
            .iter()
            .all(|todo| todo.group.as_deref() == Some("summary worker"))
    );
    assert!(
        spawn_output
            .output
            .contains("prepopulated before startup and synced")
    );

    wait_for_member_presence(&mut watcher, &watcher_session, &spawned_session)
        .await
        .expect("spawned member should appear in swarm list");

    let summary_output = {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            match tool
                .execute(
                    json!({
                        "action": "summary",
                        "target_session": spawned_session
                    }),
                    ctx.clone(),
                )
                .await
            {
                Ok(output) => break output,
                Err(err)
                    if (err.to_string().contains("Unknown session")
                        || err.to_string().contains(" is busy;"))
                        && tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(err) => panic!("summary for spawned agent should succeed: {err}"),
            }
        }
    };
    assert!(
        summary_output.output.contains("Tool call summary for")
            || summary_output.output.contains("No tool calls found for"),
        "unexpected summary output: {}",
        summary_output.output
    );

    server_task.abort();
}

/// `message` routes by the fields supplied (DM when `to_session` is set,
/// broadcast otherwise), while `broadcast` is a group send scoped to the
/// sender's spawned subtree (whole swarm when the sender is the coordinator).
/// Regression test for the bug where `message` and `broadcast` were identical
/// because the tool discarded `to_session`/`channel` for both.
#[tokio::test]
async fn communicate_message_routes_as_dm_while_broadcast_targets_swarm() {
    let _env_lock = crate::storage::lock_test_env();
    let runtime_dir = tempfile::TempDir::new().expect("runtime tempdir");
    let repo_dir = std::env::current_dir().expect("repo cwd");
    let socket_path = runtime_dir.path().join("jcode.sock");
    let _runtime = EnvGuard::set("JCODE_RUNTIME_DIR", runtime_dir.path());
    // Keep the developer's real config (agents.swarm_model, providers) out of spawns.
    let _home = EnvGuard::set("JCODE_HOME", runtime_dir.path());
    let _socket = EnvGuard::set("JCODE_SOCKET", &socket_path);
    let _debug = EnvGuard::set("JCODE_DEBUG_CONTROL", "1");
    // Independently created root sessions own separate swarms (83dbc36dc);
    // opt both clients into one shared swarm explicitly.
    let _swarm = EnvGuard::set("JCODE_SWARM_ID", "communicate-e2e-shared-swarm");

    let provider: Arc<dyn Provider> = Arc::new(DelayedTestProvider {
        delay: Duration::from_millis(100),
    });
    let server = Arc::new(Server::new(provider));
    let mut server_task = {
        let server = Arc::clone(&server);
        tokio::spawn(async move { server.run().await })
    };

    wait_for_server_socket(&socket_path, &mut server_task)
        .await
        .expect("server socket should be ready");

    let mut sender = RawClient::connect(&socket_path)
        .await
        .expect("sender should connect");
    let mut peer = RawClient::connect(&socket_path)
        .await
        .expect("peer should connect");
    sender.subscribe(&repo_dir).await.expect("sender subscribe");
    peer.subscribe(&repo_dir).await.expect("peer subscribe");

    let sender_session = sender.session_id().await.expect("sender session id");
    let peer_session = peer.session_id().await.expect("peer session id");

    // Ensure both sessions are part of the same swarm before messaging.
    wait_for_member_presence(&mut sender, &sender_session, &peer_session)
        .await
        .expect("peer should join the swarm");

    let tool = CommunicateTool::new();
    let ctx = test_ctx(&sender_session, &repo_dir);

    // `message` with a `to_session` should arrive at the peer scoped as a DM.
    let dm_output = tool
        .execute(
            json!({
                "action": "message",
                "message": "ping-dm",
                "to_session": peer_session.clone()
            }),
            ctx.clone(),
        )
        .await
        .expect("message with to_session should succeed");
    assert!(
        dm_output.output.contains("Direct message sent to"),
        "message with to_session should report a DM, got: {}",
        dm_output.output
    );
    let dm_scope = peer
        .next_message_notification(Duration::from_secs(5))
        .await
        .expect("peer should receive the targeted message");
    assert_eq!(
        dm_scope.as_deref(),
        Some("dm"),
        "message with to_session should be delivered with dm scope"
    );

    // A long DM without a sender summary must still deliver.
    let long_dm_output = tool
        .execute(
            json!({
                "action": "dm",
                "message": format!("long-dm {}", "x".repeat(244)),
                "to_session": peer_session.clone()
            }),
            ctx.clone(),
        )
        .await
        .expect("long DM without tldr should succeed");
    assert!(long_dm_output.output.contains("Direct message sent to"));
    assert_eq!(
        peer.next_message_notification(Duration::from_secs(5))
            .await
            .expect("peer should receive long DM")
            .as_deref(),
        Some("dm")
    );

    // Broadcasts are scoped to the sender's spawned subtree; the coordinator
    // keeps whole-swarm reach as an escape hatch. The peer was not spawned by
    // the sender, so promote the sender to coordinator (self-promotion is
    // allowed while the swarm has no coordinator) so the broadcast reaches it.
    // A non-coordinator `message` with no target is a mistake (forgot
    // to_session): it errors instead of broadcasting. The peer is a plain
    // agent here; the sender was elected coordinator on join.
    let peer_ctx = test_ctx(&peer_session, &repo_dir);
    let untargeted = tool
        .execute(
            json!({"action": "message", "message": "oops"}),
            peer_ctx.clone(),
        )
        .await;
    assert!(
        untargeted
            .as_ref()
            .err()
            .is_some_and(|e| e.to_string().contains("needs a target")),
        "worker message without a target should be rejected: {:?}",
        untargeted.map(|o| o.output)
    );
    // The same worker can still reach the coordinator directly.
    tool.execute(
        json!({"action": "message", "message": "hi boss", "to_session": sender_session.clone()}),
        peer_ctx,
    )
    .await
    .expect("worker message with a target still works");
    sender
        .next_message_notification(Duration::from_secs(5))
        .await
        .expect("coordinator should receive the worker's message");

    let assign_output = tool
        .execute(
            json!({
                "action": "assign_role",
                "target_session": sender_session.clone(),
                "role": "coordinator"
            }),
            ctx.clone(),
        )
        .await
        .expect("self-promotion to coordinator should succeed");
    assert!(
        assign_output.output.contains("Assigned role 'coordinator'"),
        "unexpected assign_role output: {}",
        assign_output.output
    );

    // The coordinator may message everyone by omitting the target.
    let to_all = tool
        .execute(
            json!({"action": "message", "message": "hello-all"}),
            ctx.clone(),
        )
        .await
        .expect("coordinator message without target should broadcast");
    assert!(
        to_all.output.contains("Broadcast sent"),
        "{}",
        to_all.output
    );
    assert_eq!(
        peer.next_message_notification(Duration::from_secs(5))
            .await
            .expect("peer should receive the coordinator's message")
            .as_deref(),
        Some("broadcast")
    );

    // `broadcast` should reach the peer scoped as a broadcast even though no
    // explicit target is supplied.
    let broadcast_output = tool
        .execute(
            json!({
                "action": "broadcast",
                "message": "ping-all"
            }),
            ctx.clone(),
        )
        .await
        .expect("broadcast should succeed");
    assert!(
        broadcast_output
            .output
            .contains("Broadcast sent to your spawned subtree"),
        "broadcast should report a subtree-scoped group send, got: {}",
        broadcast_output.output
    );
    let broadcast_scope = peer
        .next_message_notification(Duration::from_secs(5))
        .await
        .expect("peer should receive the broadcast");
    assert_eq!(
        broadcast_scope.as_deref(),
        Some("broadcast"),
        "broadcast should be delivered with broadcast scope"
    );

    server_task.abort();
}
