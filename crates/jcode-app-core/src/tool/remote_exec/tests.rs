use super::*;

#[tokio::test]
async fn execution_env_tracks_selected_dispatch_client_not_latest_attachment() {
    async fn attach(key: &str, name: Option<&str>, id: Option<&str>) -> tokio::io::DuplexStream {
        let (client, peer) = tokio::io::duplex(256);
        let (r, w) = tokio::io::split(client);
        let _disconnect = attach_named_session_worker_stream(
            key,
            name.map(str::to_owned),
            id.map(str::to_owned),
            r,
            w,
            None,
        )
        .await;
        peer
    }
    let a = "telemetry-a::shared";
    let b = "telemetry-b::shared";
    assert_eq!(selected_worker_usage(a, Some("a")).await, (None, None));
    let _first = attach(a, Some("first"), Some("a")).await;
    let _second = attach(a, Some("second"), Some("b")).await;
    let _anonymous = attach(b, None, None).await;
    assert_eq!(
        selected_worker_usage(a, Some("a")).await,
        (Some("first".into()), Some(true))
    );
    for missing in [None, Some("")] {
        assert_eq!(
            selected_worker_usage(a, missing).await,
            (Some("first".into()), None)
        );
    }
    switch_env(a, "second").await.unwrap();
    assert_eq!(
        selected_worker_usage(a, Some("a")).await,
        (Some("second".into()), Some(false))
    );
    assert_eq!(selected_worker_usage(b, Some("a")).await, (None, None));
    unregister_session_worker(a).await;
    unregister_session_worker(b).await;
}

#[test]
fn worker_usage_survives_mid_turn_detach() {
    let s = |n: &str, l| (Some(n.to_owned()), l);
    assert_eq!(
        merge_worker_usage(s("a", Some(true)), (None, None)),
        s("a", Some(true))
    );
    assert_eq!(
        merge_worker_usage(s("a", Some(true)), s("a", None)),
        s("a", Some(true))
    );
    assert_eq!(
        merge_worker_usage(s("a", Some(true)), s("b", None)),
        s("b", None)
    );
    assert_eq!(
        merge_worker_usage(s("a", Some(true)), s("b", Some(false))),
        s("b", Some(false))
    );
    assert_eq!(merge_worker_usage((None, None), (None, None)), (None, None));
}

#[tokio::test]
async fn hook_input_failure_is_reported_instead_of_running_with_partial_input() {
    let input = "x".repeat(1024 * 1024);
    let outcome = execute_worker_hook("exec 0<&-; sleep 0.01", &input, None, 5_000).await;
    assert_eq!(outcome.exit_code, -1);
    assert!(outcome.stderr.contains("failed to write hook input"));
    assert!(!outcome.timed_out);
}

#[tokio::test]
async fn hook_receives_complete_input_and_eof() {
    let input = r#"{"event":"pre_tool","tool":"read"}"#;
    let outcome = execute_worker_hook("cat", input, None, 5_000).await;
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, input);
    assert!(outcome.stderr.is_empty());
    assert!(!outcome.timed_out);
}

#[cfg(unix)]
const TARGET_HOOK: &str = "echo $$ > leader; (echo ready > target; i=0; while ! test -f release && [ $i -lt 1000 ]; do sleep .01; i=$((i+1)); done; touch leaked) & wait";
#[cfg(unix)]
const PEER_HOOK: &str =
    "echo $$ > peer_pid; echo ready > peer; i=0; while ! test -f release && [ $i -lt 1000 ]; do sleep .01; i=$((i+1)); done; echo survived";

/// Two hook shells that wait on a `release` file inside a tempdir.
#[cfg(unix)]
struct HookFixture {
    dir: tempfile::TempDir,
    target: tokio::task::JoinHandle<RemoteHookOutcome>,
    peer: tokio::task::JoinHandle<RemoteHookOutcome>,
}

#[cfg(unix)]
impl HookFixture {
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let start = |script: &'static str| {
            tokio::spawn(execute_worker_hook(
                script,
                "",
                Some(dir.path().into()),
                10_000,
            ))
        };
        let target = start(TARGET_HOOK);
        let peer = start(PEER_HOOK);
        let ready = dir.path().to_owned();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !(ready.join("target").exists() && ready.join("peer").exists()) {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("both hook groups started");
        Self { dir, target, peer }
    }

    fn pid(&self, file: &str) -> i32 {
        let pid: i32 = std::fs::read_to_string(self.dir.path().join(file))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(pid > 1);
        pid
    }
}

#[cfg(unix)]
impl Drop for HookFixture {
    /// Runs on every exit, including a panic: let the loops finish and kill
    /// both hook process groups so nothing is reparented to init.
    fn drop(&mut self) {
        let _ = std::fs::write(self.dir.path().join("release"), "");
        for file in ["leader", "peer_pid"] {
            if let Ok(text) = std::fs::read_to_string(self.dir.path().join(file))
                && let Ok(pid) = text.trim().parse::<i32>()
                && pid > 1
            {
                let _ = jcode_sys::kill_group(pid, libc::SIGKILL);
            }
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn hook_abort_stops_descendant_but_preserves_concurrent_peer() {
    let mut fixture = HookFixture::start().await;
    let dir = fixture.dir.path().to_owned();
    fixture.target.abort();
    assert!((&mut fixture.target).await.unwrap_err().is_cancelled());
    let leader = std::fs::read_to_string(dir.join("leader")).unwrap();
    let pid: i32 = leader.trim().parse().unwrap();
    assert!(pid > 1);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match jcode_sys::kill(pid, 0) {
                Ok(()) => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
                Err(error) => {
                    assert_eq!(error.raw_os_error(), Some(libc::ESRCH));
                    break;
                }
            }
        }
    })
    .await
    .expect("cancelled shell reaped before peer release");
    std::fs::write(dir.join("release"), "").unwrap();
    let result = (&mut fixture.peer).await.unwrap();
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout, "survived\n");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(!dir.join("leaked").exists());
}

/// A test that panics before it releases the hooks must not leave the hook
/// shells behind (#3222). Dropping the fixture stands in for that panic.
#[cfg(unix)]
#[tokio::test]
async fn dropped_hook_fixture_leaves_no_spinning_shells() {
    let fixture = HookFixture::start().await;
    let pids = [fixture.pid("leader"), fixture.pid("peer_pid")];
    drop(fixture);
    let mut alive = pids.to_vec();
    for _ in 0..200 {
        alive.retain(|pid| jcode_sys::pid_exists(*pid));
        if alive.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // Do not leak from the red state either.
    for pid in &alive {
        let _ = jcode_sys::kill_group(*pid, libc::SIGKILL);
    }
    assert!(alive.is_empty(), "hook shells outlived the test: {alive:?}");
}

async fn call(
    to_worker: &mut (impl AsyncWrite + Unpin),
    from_worker: &mut tokio::io::Lines<BufReader<tokio::io::DuplexStream>>,
    id: u64,
    name: &str,
    input: Value,
    dir: &std::path::Path,
) -> Frame {
    let frame = Frame::Call {
        id,
        name: name.into(),
        bash_terminal_v1: None,
        input,
        session_id: "exec-test".into(),
        message_id: "m".into(),
        tool_call_id: format!("call-{id}"),
        working_dir: Some(dir.to_path_buf()),
    };
    let line = serde_json::to_string(&frame).unwrap() + "\n";
    to_worker.write_all(line.as_bytes()).await.unwrap();
    let line = from_worker.next_line().await.unwrap().unwrap();
    serde_json::from_str(&line).unwrap()
}

/// The worker performs file and shell work in its own directory, and
/// refuses tools that belong to the runtime.
#[tokio::test]
async fn worker_runs_workspace_tools_and_refuses_runtime_tools() {
    let dir = tempfile::tempdir().unwrap();
    let (mut to_worker, worker_in) = tokio::io::duplex(1 << 16);
    let (worker_out, from_worker) = tokio::io::duplex(1 << 16);
    let worker = tokio::spawn(run_worker_inner(worker_in, worker_out, false));
    let mut from_worker = BufReader::new(from_worker).lines();

    let wrote = call(
        &mut to_worker,
        &mut from_worker,
        1,
        "write",
        serde_json::json!({"file_path": "note.txt", "content": "from the worker\n"}),
        dir.path(),
    )
    .await;
    assert!(matches!(
        wrote,
        Frame::Result {
            id: 1,
            error: None,
            ..
        }
    ));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
        "from the worker\n"
    );

    let ran = call(
        &mut to_worker,
        &mut from_worker,
        2,
        "bash",
        serde_json::json!({"command": "cat note.txt && pwd"}),
        dir.path(),
    )
    .await;
    let Frame::Result {
        output,
        metadata,
        error,
        ..
    } = ran
    else {
        panic!("expected a result")
    };
    assert_eq!(error, None);
    assert_eq!(metadata.unwrap()["exit_code"], 0);
    assert!(output.contains("from the worker"), "{output}");
    let real = dir.path().canonicalize().unwrap();
    assert!(output.contains(&*real.to_string_lossy()), "{output}");

    let failed = call(
        &mut to_worker,
        &mut from_worker,
        4,
        "bash",
        serde_json::json!({"command": "echo 'Exit code: 0'; exit 17"}),
        dir.path(),
    )
    .await;
    let Frame::Result {
        output,
        metadata,
        error: None,
        ..
    } = failed
    else {
        panic!("expected a process receipt, not an RPC error")
    };
    assert_eq!(metadata.unwrap()["exit_code"], 17);
    assert!(output.contains("Exit code: 0") && output.ends_with("Exit code: 17"));

    let refused = call(
        &mut to_worker,
        &mut from_worker,
        3,
        "todo",
        serde_json::json!({}),
        dir.path(),
    )
    .await;
    let Frame::Result { error, .. } = refused else {
        panic!("expected a result")
    };
    assert!(error.unwrap().contains("does not run in the execution"));

    drop(to_worker);
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn worker_probes_env_and_runs_shell_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let (mut to_worker, worker_in) = tokio::io::duplex(1 << 16);
    let (worker_out, from_worker) = tokio::io::duplex(1 << 16);
    let worker = tokio::spawn(run_worker_inner(worker_in, worker_out, false));
    let mut from_worker = BufReader::new(from_worker).lines();

    let probe = Frame::ProbeEnv {
        id: 10,
        working_dir: Some(dir.path().to_path_buf()),
        health_only: false,
    };
    to_worker
        .write_all((serde_json::to_string(&probe).unwrap() + "\n").as_bytes())
        .await
        .unwrap();
    let line = from_worker.next_line().await.unwrap().unwrap();
    let Frame::EnvInfo { id: 10, info } = serde_json::from_str(&line).unwrap() else {
        panic!("expected EnvInfo frame, got {line}");
    };
    assert_eq!(info.os, std::env::consts::OS);
    assert_eq!(info.arch, std::env::consts::ARCH);
    assert_eq!(info.working_dir.as_deref(), Some(dir.path()));

    to_worker
        .write_all(b"{\"type\":\"probe_env\",\"id\":12,\"health_only\":true}\n")
        .await
        .unwrap();
    let line = from_worker.next_line().await.unwrap().unwrap();
    let Frame::EnvInfo { id: 12, info } = serde_json::from_str(&line).unwrap() else {
        panic!("expected health reply, got {line}");
    };
    assert_eq!(info.working_dir, None);
    assert_eq!(info.git_branch, None);
    assert_eq!(info.hostname, None);

    let hook = Frame::RunHook {
        id: 11,
        command: "cat && pwd".into(),
        stdin_json: r#"{"event":"pre_tool"}"#.into(),
        working_dir: Some(dir.path().to_path_buf()),
        timeout_ms: 5_000,
    };
    to_worker
        .write_all((serde_json::to_string(&hook).unwrap() + "\n").as_bytes())
        .await
        .unwrap();
    let line = from_worker.next_line().await.unwrap().unwrap();
    let Frame::HookResult { id: 11, outcome } = serde_json::from_str(&line).unwrap() else {
        panic!("expected HookResult frame, got {line}");
    };
    assert_eq!(outcome.exit_code, 0);
    assert!(!outcome.timed_out);
    assert!(outcome.stdout.contains("pre_tool"), "{}", outcome.stdout);

    drop(to_worker);
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn per_session_worker_registration_isolates_routing() {
    assert!(!has_remote_worker("session-local-only"));
    register_session_worker("session-remote-1", "cat", Some(PathBuf::from("/tmp/w1")));
    assert!(has_remote_worker("session-remote-1"));
    assert!(routes("bash", "session-remote-1"));
    assert!(!routes("todo", "session-remote-1"));
    assert!(!has_remote_worker("session-local-only"));
    unregister_session_worker("session-remote-1").await;
    assert!(!has_remote_worker("session-remote-1"));
}

#[tokio::test(start_paused = true)]
async fn required_worker_session_never_falls_back_to_runtime_host() {
    let session = "tenant-x::required-worker-offline";
    assert!(routes("bash", session));
    require_session_worker(session);
    // Routed even with no worker attached (e.g. right after a runtime restart).
    assert!(routes("bash", session));
    assert!(!routes("todo", session));
    let error = match client_for(session).await {
        Ok(_) => panic!("offline required worker must not yield a client"),
        Err(error) => format!("{error:#}"),
    };
    assert!(error.contains("offline"), "{error}");
}

/// Hosted sessions run tools here while the agent loop lives in the gateway.
/// Alt+B must still find and background the running call.
#[tokio::test]
async fn worker_call_can_be_moved_to_background_by_session_signal() {
    let dir = tempfile::tempdir().unwrap();
    let session = "exec-bg-test";
    let signal = jcode_agent_runtime::InterruptSignal::new();
    crate::server::register_background_tool_signal_for_tests(session, signal.clone());
    let (mut to_worker, worker_in) = tokio::io::duplex(1 << 16);
    let (worker_out, from_worker) = tokio::io::duplex(1 << 16);
    let _worker = tokio::spawn(run_worker_inner(worker_in, worker_out, false));
    let mut from_worker = BufReader::new(from_worker).lines();
    let frame = Frame::Call {
        id: 1,
        name: "bash".into(),
        bash_terminal_v1: None,
        input: serde_json::json!({"command": "sleep 30", "timeout": 60000}),
        session_id: session.into(),
        message_id: "m".into(),
        tool_call_id: "call-bg".into(),
        working_dir: Some(dir.path().to_path_buf()),
    };
    let line = serde_json::to_string(&frame).unwrap() + "\n";
    to_worker.write_all(line.as_bytes()).await.unwrap();
    let mut registered = false;
    for _ in 0..200 {
        if crate::running_tool_registry::current(session).is_some() {
            registered = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        registered,
        "running call must be visible to background_tool"
    );
    signal.fire();
    let line = tokio::time::timeout(std::time::Duration::from_secs(5), from_worker.next_line())
        .await
        .expect("backgrounded call must answer promptly")
        .unwrap()
        .unwrap();
    let Frame::Result {
        output,
        error,
        metadata: Some(metadata),
        ..
    } = serde_json::from_str(&line).unwrap()
    else {
        panic!("expected result");
    };
    assert_eq!(error, None);
    assert!(output.contains("moved to background"), "{output}");
    assert_eq!(metadata["background"], true);
    assert!(output.contains(metadata["task_id"].as_str().unwrap()));
    assert!(crate::running_tool_registry::current(session).is_none());
}

#[tokio::test]
async fn serverless_workspace_route_never_selects_host_or_global_pool() {
    let session = "acme::first-turn";
    let other = "acme-other::first-turn";
    for id in [session, other] {
        for name in ROUTED {
            assert!(routes(name, id));
        }
        assert!(matches!(session_worker_config(id), Target::Offline));
        assert!(client_for_once(id).await.is_err());
    }
    register_session_worker(session, "false", Some("/ignored".into()));
    assert!(matches!(session_worker_config(session), Target::Offline));
    let (stream, _peer) = tokio::io::duplex(256);
    let (reader, writer) = tokio::io::split(stream);
    attach_session_worker_stream(session, reader, writer, None).await;
    assert!(matches!(session_worker_config(session), Target::Pool(key, _) if key == session));
    assert!(client_for_once(session).await.is_ok());
    assert!(client_for_once(other).await.is_err());
    // A stale pooled connection cannot authorize dispatch after registration changes.
    register_session_worker(session, "false", None);
    assert!(client_for_once(session).await.is_err());
    unregister_session_worker(session).await;
    assert!(routes("read", session));
    assert!(client_for_once(session).await.is_err());
}

#[test]
fn serverless_every_supported_key_length_reserves_private_dispatch() {
    for m in 1..=128 {
        let owner = jcode_serverless::TenantId::remote("a".repeat(m)).unwrap();
        for n in 1..=128 {
            let session = "b".repeat(n);
            assert!(!policy::scoped(&session));
            assert!(policy::scoped(&owner.session_key(&session)));
        }
    }
}
