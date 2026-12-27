use super::*;
use jcode_serverless::auth_proxy::TenantGrantSigner;
use jcode_serverless::gateway::{
    AccountVerifier, GatewayHandlers, ServerlessGateway, TurnExecutor, TurnResult,
};
use jcode_serverless::{SecretString, TenantId};
use std::sync::Arc;

#[path = "serverless_client/worker_live_tests.rs"]
mod worker_live_tests;

#[test]
fn claude_bootstrap_refresh_selects_expired_and_near_expiry_accounts() {
    let now = 1_000_000;
    for expires in [0, now - 1, now, now + 299_999, now + 300_000] {
        assert!(claude_bootstrap_refresh_needed(expires, "refresh", now));
    }
    assert!(!claude_bootstrap_refresh_needed(
        now + 300_001,
        "refresh",
        now
    ));
    for refresh in ["", " \t"] {
        assert!(!claude_bootstrap_refresh_needed(now - 1, refresh, now));
    }
}

#[tokio::test]
async fn claude_bootstrap_refresh_isolates_failure_and_bounds_wait() {
    let _runtime = crate::serverless_client::test_runtime();
    let completed = std::sync::atomic::AtomicUsize::new(0);
    refresh_bootstrap_accounts([0, 1, 2], Duration::from_millis(10), |account| {
        let completed = &completed;
        async move {
            match account {
                0 => anyhow::bail!("mock rejection"),
                1 => std::future::pending::<Result<()>>().await,
                _ => {
                    completed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(())
                }
            }
        }
    })
    .await;
    assert_eq!(completed.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn expired_oauth_is_not_uploaded_after_refresh_failure() {
    assert!(oauth_upload_is_live(None, 1000));
    assert!(oauth_upload_is_live(Some(1001), 1000));
    assert!(!oauth_upload_is_live(Some(1000), 1000));
    assert!(!oauth_upload_is_live(Some(999), 1000));
}

#[tokio::test]
async fn oauth_bootstrap_refresh_bounds_parallel_network_work() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let active = AtomicUsize::new(0);
    let peak = AtomicUsize::new(0);
    let completed = AtomicUsize::new(0);
    refresh_bootstrap_accounts(0..8, Duration::from_secs(1), |_| {
        let (active, peak, completed) = (&active, &peak, &completed);
        async move {
            let count = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(count, Ordering::SeqCst);
            tokio::task::yield_now().await;
            active.fetch_sub(1, Ordering::SeqCst);
            completed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    })
    .await;
    assert_eq!(completed.load(Ordering::SeqCst), 8);
    assert_eq!(peak.load(Ordering::SeqCst), 2);
}

#[test]
fn reexec_runtime_mode_is_explicit_even_when_local() {
    for runtime in [None, Some(""), Some(" \t")] {
        assert_eq!(runtime_arg_for(runtime), "--no-serverless");
    }
    for runtime in [Some("serverless"), Some("runtime.jcode.sh")] {
        assert_eq!(runtime_arg_for(runtime), "--serverless");
    }
}

#[test]
fn terminal_receipt_outranks_legacy_quota_and_credential_rewrites() {
    use jcode_provider_core::recovery::{TurnStop, turn_stop};
    for stop in [
        TurnStop::Unknown,
        TurnStop::CommittedWork,
        TurnStop::RetryBudget,
        TurnStop::Cancelled,
    ] {
        for body in [
            format!(
                "turn execution or persistence failed: Anthropic BYOK error (429 Too Many Requests): {}",
                stop.marker()
            ),
            serde_json::json!({"code":"serverless_hours_exhausted", "reason":stop.marker()})
                .to_string(),
        ] {
            let error = turn_outcome(reqwest::StatusCode::BAD_GATEWAY, body)
                .err()
                .unwrap();
            let message = error.to_string();
            assert_eq!(turn_stop(&message), Some(stop));
            assert!(
                message.starts_with("turn failed (502 Bad Gateway)"),
                "{message}"
            );
            assert!(!is_missing_vault_account(&error));
            assert!(
                !jcode_provider_core::classify_failover_error_message(&message).should_failover()
            );
            assert!(crate::network_retry::classify_network_interruption(error.as_ref()).is_none());
        }
    }
}

#[test]
fn legacy_gateway_recovers_only_explicit_upstream_client_status() {
    use reqwest::StatusCode;
    for code in [400, 401, 402, 403, 404, 429] {
        let body = format!(
            "turn execution or persistence failed: Anthropic BYOK error ({code} upstream): rejected"
        );
        assert_eq!(
            effective_turn_failure_status(StatusCode::BAD_GATEWAY, &body).as_u16(),
            code
        );
        // The actual gateway status wins when it is not the legacy 502.
        assert_eq!(
            effective_turn_failure_status(StatusCode::UNAUTHORIZED, &body),
            StatusCode::UNAUTHORIZED
        );
    }
    for body in [
        "turn execution or persistence failed: connection reset at 14290ms",
        "turn execution or persistence failed: Anthropic BYOK error (529 overloaded): retry later",
        "turn execution or persistence failed: Anthropic BYOK error (429 incomplete",
        "turn execution or persistence failed: Anthropic BYOK error (not a status): rejected",
        "unrelated gateway page mentions Anthropic BYOK error (429 throttled)",
    ] {
        assert_eq!(
            effective_turn_failure_status(StatusCode::BAD_GATEWAY, body),
            StatusCode::BAD_GATEWAY,
            "{body}"
        );
    }
}

#[test]
fn turn_plan_title_reads_only_current_explicit_session_title() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _env = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    let path = home.path().join("todos");
    std::fs::create_dir(&path).unwrap();
    let file = path.join("session-a-plan.json");
    for (plan, expected) in [
        (r#"{"user_intention":"private prompt"}"#, None),
        (r#"{"title":"First title"}"#, Some("First title")),
        (r#"{"title":"New title"}"#, Some("New title")),
    ] {
        std::fs::write(&file, plan).unwrap();
        assert_eq!(turn_plan_title("session-a").as_deref(), expected);
        assert_eq!(turn_plan_title("session-b"), None);
    }
}

#[test]
fn turn_plan_title_is_optional_and_utf8_bounded() {
    assert_eq!(bounded_plan_title(None), None);
    assert_eq!(bounded_plan_title(Some(" \n")), None);
    assert_eq!(bounded_plan_title(Some("  雨  ")).as_deref(), Some("雨"));
    let prefix = "a".repeat(254);
    assert_eq!(
        bounded_plan_title(Some(&format!("{prefix}雨"))),
        Some(prefix)
    );
    assert_eq!(turn_plan_title("../another-session"), None);
}

#[tokio::test]
async fn submitted_turn_reports_running_client_version() {
    let _runtime = crate::serverless_client::test_runtime();
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut lines = BufReader::new(&mut socket).lines();
        let mut versions = Vec::new();
        let mut systems = Vec::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("x-jcode-client-version")
            {
                versions.push(value.trim().to_owned());
            } else if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("x-jcode-client-os")
            {
                systems.push(value.trim().to_owned());
            }
        }
        socket
            .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        assert_eq!(systems, [std::env::consts::OS]);
        versions
    });
    let _ = send_turn(&url, "version-test", "grant", "anthropic", "hello").await;
    assert_eq!(server.await.unwrap(), [client_version_header()]);
}

async fn mock_gateway_turn_error(status: &'static str, body: &'static str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server =
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            loop {
                let n = socket.read(&mut buffer).await.unwrap();
                assert!(n > 0);
                request.extend_from_slice(&buffer[..n]);
                if let Some(header_end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..header_end]);
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap();
                    if request.len() >= header_end + 4 + length {
                        break;
                    }
                }
            }
            socket.write_all(format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ).as_bytes()).await.unwrap();
        });
    let error = send_turn(&url, "s-legacy", "test-grant", "anthropic", "hello")
        .await
        .unwrap_err()
        .to_string();
    server.await.unwrap();
    error
}

#[tokio::test]
async fn only_missing_vault_conflict_invalidates_cached_grant() {
    let _lock = crate::storage::lock_test_env();
    let _runtime = crate::storage::test_runtime_dir();
    let home = tempfile::tempdir().unwrap();
    let _env = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    let cache = grant_cache_path().unwrap();
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    std::fs::write(&cache, "cached grant fixture").unwrap();
    mock_gateway_turn_error("409 Conflict", "session busy").await;
    assert!(cache.exists());
    let error = mock_gateway_turn_error("409 Conflict", "turn execution or persistence failed: selected serverless account is not in the uploaded vault").await;
    assert!(error.starts_with(MISSING_VAULT_ACCOUNT));
    assert!(!cache.exists());
}

#[tokio::test]
async fn legacy_gateway_rate_limit_is_not_reported_as_connection_failure() {
    let _runtime = crate::serverless_client::test_runtime();
    let body = "turn execution or persistence failed: Anthropic BYOK error (429 Too Many Requests): This request would exceed your account's rate limit. Please try again later.";
    let error = mock_gateway_turn_error("502 Bad Gateway", body).await;
    assert!(
        error.starts_with("turn failed (429 Too Many Requests):"),
        "{error}"
    );
    assert!(!error.contains("502 Bad Gateway"), "{error}");
    assert!(error.contains("account's rate limit"));
    assert!(jcode_provider_core::classify_failover_error_message(&error).should_failover());
}

#[tokio::test]
async fn ssh_free_client_exchanges_grant_and_runs_turn() {
    let dir = tempfile::tempdir().unwrap();
    let signer = TenantGrantSigner::new(SecretString::new("client-test-key"));
    let verifier: AccountVerifier = Arc::new(|tok| {
        Box::pin(async move {
            if tok == "jcode-free-user-token" {
                TenantId::remote("free-user-42")
            } else {
                anyhow::bail!("unauthorized")
            }
        })
    });
    let exec: TurnExecutor = Arc::new(|ctx, sid, req| {
        Box::pin(async move {
            Ok(TurnResult {
                usage: None,
                served_account: None,
                context: None,
                response: format!(
                    "tenant={} session={} echo={}",
                    ctx.tenant_id().as_key(),
                    sid,
                    req.prompt
                ),
            })
        })
    });

    let gw = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse().unwrap(),
        dir.path().to_path_buf(),
        "http://127.0.0.1:8787".to_string(),
        signer,
        GatewayHandlers {
            mobile_models: None,
            mobile_oauth: None,
            turn_admission: None,
            turn_executor: Some(exec),
            worker_attach: None,
            mobile_device: None,
            account_verifier: Some(verifier),
            reload_handler: None,
            admin_token: None,
            max_turns_per_minute: None,
        },
    )
    .await
    .unwrap();

    let url = format!("http://{}", gw.addr());
    let exch = exchange_grant(&url, "jcode-free-user-token", "anthropic", HashMap::new())
        .await
        .unwrap();
    assert_eq!(exch.tenant_id, "free-user-42");

    let reply = send_turn(&url, "s-public", &exch.grant, "anthropic", "hello world")
        .await
        .unwrap();
    assert_eq!(
        reply,
        "tenant=free-user-42 session=s-public echo=hello world"
    );
}

#[test]
fn missing_vault_account_errors_trigger_reupload_only_for_that_failure() {
    let missing = anyhow::anyhow!("{MISSING_VAULT_ACCOUNT} Check that ...");
    assert!(is_missing_vault_account(&missing));
    assert!(!is_missing_vault_account(&anyhow::anyhow!(
        "turn failed (502): boom"
    )));
    assert!(!is_missing_vault_account(
        &anyhow::anyhow!("x").context("The selected serverless account is unavailable.")
    ));
}

#[test]
fn live_relay_mirrors_gateway_card_only_to_bound_session() {
    use crate::{serverless_todos, todo};
    use jcode_serverless::gateway::LiveTurnProgress;
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _env = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    let remote = "tenant::session-a";
    let mut last = None;
    assert!(serverless_todos::snapshot(remote, &mut last).is_none());
    let item = todo::TodoItem {
        id: "1".into(),
        content: "Say hi".into(),
        status: "in_progress".into(),
        ..Default::default()
    };
    todo::save_todos(remote, std::slice::from_ref(&item)).unwrap();
    todo::save_plan(
        remote,
        &todo::TodoPlan {
            title: Some("Greetings".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let goal = todo::TodoGoal {
        feedback_loop: Some("Read worker reply".into()),
        ..Default::default()
    };
    todo::save_goals(remote, std::slice::from_ref(&goal)).unwrap();
    let event = serverless_todos::snapshot(remote, &mut last).unwrap();
    assert!(
        serverless_todos::apply("../bad", last.as_deref().unwrap(), &Default::default()).is_err()
    );
    assert!(serverless_todos::snapshot(remote, &mut last).is_none());
    let mut p = LiveTurnProgress::default();
    p.events
        .push(serde_json::from_value(serde_json::to_value(event).unwrap()).unwrap());
    let mut relay = LiveRelay::default();
    assert!(
        relay
            .progress(Progress::Snapshot(p.clone()), "session-a")
            .is_empty()
    );
    assert_eq!(todo::load_todos("session-a").unwrap(), [item]);
    assert_eq!(todo::load_goals("session-a").unwrap(), [goal]);
    assert_eq!(turn_plan_title("session-a").as_deref(), Some("Greetings"));
    assert!(todo::load_todos("session-b").unwrap().is_empty());
    todo::save_todos(remote, &[]).unwrap();
    p.events
        .push(serverless_todos::snapshot(remote, &mut last).unwrap());
    assert!(
        relay
            .progress(Progress::Snapshot(p.clone()), "session-a")
            .is_empty()
    );
    assert!(todo::load_todos("session-a").unwrap().is_empty());
}

#[test]
fn silent_video_preview_is_shown_once_without_changing_the_answer() {
    let mut relay = LiveRelay::default();
    let mut p = jcode_serverless::gateway::LiveTurnProgress {
        silent_video_preview: true,
        ..Default::default()
    };
    assert!(
        matches!(&relay.progress(Progress::Snapshot(p.clone()), "test")[..],
        [crate::message::StreamEvent::StatusDetail { detail }] if detail.contains("without audio"))
    );
    p.seq += 1;
    assert!(
        relay
            .progress(Progress::Snapshot(p.clone()), "test")
            .is_empty()
    );
    assert!(relay.progress(Progress::Handoff, "test").is_empty());
    assert!(
        relay
            .progress(Progress::Snapshot(p.clone()), "test")
            .is_empty()
    );
    assert!(!relay.shown_any);
    assert_eq!(relay.final_rest("answer".into()), "answer");
}

#[test]
fn live_relay_renders_remote_tools_and_reasoning_like_a_local_turn() {
    use crate::message::StreamEvent as S;
    use jcode_serverless::gateway::{LiveTurnEvent as L, LiveTurnProgress};
    let mut relay = LiveRelay::default();
    // An older-style text snapshot arrives before the first event.
    let mut p = LiveTurnProgress {
        text: "Let me ".into(),
        ..Default::default()
    };
    assert!(
        matches!(&relay.progress(Progress::Snapshot(p.clone()), "test")[..], [S::TextDelta(t)] if t == "Let me ")
    );
    p.text.push_str("look.");
    p.events = vec![
        L::Reasoning { text: "hmm".into() },
        L::ReasoningDone {
            duration_secs: Some(1.5),
        },
        L::Text {
            text: "Let me look.".into(),
        },
        L::ToolStart {
            id: "t1".into(),
            name: "read".into(),
        },
        L::ToolInput {
            id: Some("t1".into()),
            delta: "{\"path\":\"a\"}".into(),
        },
        L::ToolExec { id: "t1".into() },
        L::ToolDone {
            id: "t1".into(),
            output: "contents".into(),
            is_error: false,
        },
        L::Text {
            text: "Done".into(),
        },
    ];
    let out = relay.progress(Progress::Snapshot(p.clone()), "test");
    assert!(matches!(&out[0], S::ThinkingDelta(t) if t == "hmm"));
    assert!(matches!(&out[1], S::ThinkingDone { duration_secs } if *duration_secs == 1.5));
    // Only the not-yet-shown part of the text event is emitted.
    assert!(matches!(&out[2], S::TextDelta(t) if t == "look."));
    assert!(matches!(&out[3], S::ToolUseStart { id, name } if id == "t1" && name == "read"));
    assert!(matches!(&out[4], S::ToolInputDeltaFor { id, .. } if id == "t1"));
    assert!(matches!(&out[5], S::ToolUseEndFor { id } if id == "t1"));
    assert!(
        matches!(&out[6], S::ToolResult { tool_use_id, content, is_error: false } if tool_use_id == "t1" && content == "contents")
    );
    assert!(matches!(&out[7], S::TextDelta(t) if t == "Done"));
    assert_eq!(out.len(), 8);
    // Replayed snapshots are not re-rendered.
    assert!(
        relay
            .progress(Progress::Snapshot(p.clone()), "test")
            .is_empty()
    );
    // The final reply is the last assistant message: no duplicate append.
    assert_eq!(relay.final_rest("Done, all good".into()), ", all good");
}

#[test]
fn live_relay_final_rest_without_live_text_returns_whole_reply() {
    assert!(!LiveRelay::default().shown_any);
    assert_eq!(LiveRelay::default().final_rest("hi".into()), "hi");
}

#[test]
fn hosted_vault_repair_requires_the_exact_saved_account() {
    use jcode_provider_core::{VaultAccountRoute, VaultRoutingManifest};
    let manifest = VaultRoutingManifest {
        version: jcode_provider_core::VAULT_ROUTING_MANIFEST_VERSION,
        routes: vec![VaultAccountRoute {
            provider: "openai".into(),
            slot: "openai".into(),
            account_key: "openai:work".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let present = |method: &str| {
        crate::serverless_runtime::snapshot_contains_route(
            "openai",
            &jcode_serverless::gateway::TurnRoute {
                model: "gpt-future-2099".into(),
                api_method: Some(method.into()),
            },
            &manifest,
        )
    };
    assert!(present("openai-oauth@work"));
    assert!(present("openai-oauth"));
    assert!(!present("openai-oauth@personal"));
    assert!(!present("openai-api-key"));
    assert!(!present("claude-oauth@work"));
}

// A panic inside the detached turn task (here the test-support runtime-dir
// guard) must surface as a stream error. Before, the consumer awaited forever
// while holding the process-wide test env lock.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // the env lock must span the whole turn
async fn panicking_turn_task_fails_the_stream_instead_of_hanging() {
    use crate::provider::Provider as _;
    use futures::StreamExt as _;
    let _lock = crate::storage::lock_test_env();
    let saved = jcode_env::var("JCODE_RUNTIME_DIR").ok();
    crate::env::remove_var("JCODE_RUNTIME_DIR");
    let provider = ServerlessGatewayProvider {
        inference: None,
        gateway_url: "http://127.0.0.1:9".into(),
        grant: "grant".into(),
        grant_lifecycle: None,
        selection: std::sync::Mutex::new(exact_route::Selection::new("anthropic".into())),
        serving: Default::default(),
        interrupts: Default::default(),
        execution: exec_worker::ExecutionWorker::new(std::env::temp_dir()),
    };
    provider.set_session_id("panic-session");
    let mut events = provider
        .complete(&[crate::message::Message::user("hello")], &[], "sys", None)
        .await
        .unwrap();
    let outcome = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(event) = events.next().await {
            if let Err(error) = event {
                return Some(error.to_string());
            }
        }
        None
    })
    .await;
    if let Some(value) = saved {
        crate::env::set_var("JCODE_RUNTIME_DIR", value);
    }
    let error = outcome.expect("stream hung after a task panic");
    assert!(error.expect("stream ended silently").contains("panicked"));
}
