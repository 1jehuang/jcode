use super::*;
use crate::serverless_client::{
    NativeTurn, exec_worker::ExecutionWorker, live_relay::progress_channel, send_turn_detailed,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

type Socket = BufReader<TcpStream>;
const SUPPORTED: &str =
    r#"{"capabilities":["turn_context.v1","turns.cancel.v1","turns.stream.v1"]}"#;

#[test]
fn proxy_capable_or_noncanonical_clients_never_carry_account_credentials() {
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let custom = TurnClient::new("https://example.invalid").unwrap();
    assert!(custom.for_account().is_none());
    for key in ["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"] {
        let _proxy = jcode_env::EnvVarGuard::set(key, "http://127.0.0.1:9");
        let client = TurnClient::new(DEFAULT_SERVERLESS_URL).unwrap();
        assert!(client.for_account().is_none());
    }
}

#[test]
fn never_predial_an_unverified_custom_balancer() {
    assert!(Warmup::request_routed(DEFAULT_SERVERLESS_URL));
    for custom in [
        "https://custom.example",
        "https://runtime.jcode.sh.example",
        "https://user@runtime.jcode.sh",
        "http://192.0.2.3:8443",
        "http://127.0.0.1:4000/path",
    ] {
        assert!(!Warmup::request_routed(custom));
    }
}

async fn headers(socket: &mut Socket) -> String {
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert!(socket.read_line(&mut headers).await.unwrap() > 0);
    }
    headers.to_ascii_lowercase()
}

async fn reply(socket: &mut Socket, data: &str) {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{data}",
        data.len()
    );
    socket
        .get_mut()
        .write_all(response.as_bytes())
        .await
        .unwrap();
}

fn anonymous(request: &str) {
    assert!(request.starts_with("get /health "));
    for name in ["authorization:", "x-jcode-", "private", "session-"] {
        assert!(!request.contains(name));
    }
}

// The idle worker socket cannot identify a session or even send an HTTP
// header. The other socket can only ask for anonymous gateway capabilities.
async fn idle(warmup: &Warmup, listener: &TcpListener, url: &str) -> (Socket, Socket) {
    warmup.subscribe(url, None, "openai");
    warmup.subscribe(url, None, "openai");
    accept_idle(warmup, listener).await
}

async fn accept_partial(listener: &TcpListener) -> (Socket, Socket) {
    let mut a = BufReader::new(listener.accept().await.unwrap().0);
    let mut b = BufReader::new(listener.accept().await.unwrap().0);
    tokio::select! {
        x = headers(&mut a) => { anonymous(&x); (a,b) },
        x = headers(&mut b) => { anonymous(&x); (b,a) },
    }
}

async fn wait_for_dials(warmup: &Warmup, wait_http: bool) {
    loop {
        let ready = warmup
            .0
            .lock()
            .unwrap()
            .attempt
            .as_ref()
            .unwrap()
            .ready
            .clone();
        let complete = {
            let r = ready.lock().unwrap();
            (!wait_http || r.http_ready) && r.worker.is_some()
        };
        if complete {
            break;
        }
        tokio::task::yield_now().await;
    }
}

async fn accept_idle(warmup: &Warmup, listener: &TcpListener) -> (Socket, Socket) {
    let (mut turn, mut worker) = accept_partial(listener).await;
    reply(&mut turn, SUPPORTED).await;
    wait_for_dials(warmup, true).await;
    assert!(
        timeout(Duration::from_millis(25), worker.read_u8())
            .await
            .is_err()
    );
    assert!(
        timeout(Duration::from_millis(25), listener.accept())
            .await
            .is_err()
    );
    (turn, worker)
}

#[tokio::test]
async fn late_idle_reply_returns_its_socket_but_not_its_capabilities() {
    timeout(Duration::from_secs(5), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let warmup = Warmup::default();
        warmup.subscribe(&url, None, "openai");
        let (mut http, _worker) = accept_partial(&listener).await;
        let taken = warmup.take(&url);
        assert!(!taken.http_ready);
        let client = taken.turn.unwrap();
        assert!(warmup.take(&url).turn.is_none());
        reply(&mut http, SUPPORTED).await;
        // Only the test waits, to force the idle return to win this race.
        taken.priming.unwrap().await.unwrap();
        let check = conversation::check_gateway(&client.http, &url, None, false);
        let server = async {
            anonymous(&headers(&mut http).await);
            reply(&mut http, r#"{"capabilities":[]}"#).await;
        };
        let (result, ()) = tokio::join!(check, server);
        assert!(result.is_err());
    })
    .await
    .expect("a late idle socket should return to the foreground pool");
}

#[tokio::test]
async fn unanswered_idle_probe_never_blocks_live_admission() {
    let home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    timeout(Duration::from_secs(5), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let execution = ExecutionWorker::new(home.root().into());
        execution.warmup.subscribe(&url, None, "openai");
        let (mut idle, mut worker) = accept_partial(&listener).await;
        wait_for_dials(&execution.warmup, false).await;
        let sid = "session-partial";
        execution.set_session_id(sid);
        let (progress, _events) = progress_channel();
        let native = NativeTurn {
            execution: &execution,
            generation: execution.generation(),
            local_input: None,
            grant_lifecycle: None,
            progress: &progress,
            interleaves: None,
        };
        let server = async {
            let upgrade = headers(&mut worker).await;
            assert!(upgrade.starts_with("post /v1/sessions/session-partial/worker "));
            let mut http = BufReader::new(listener.accept().await.unwrap().0);
            anonymous(&headers(&mut http).await);
            reply(&mut http, r#"{"capabilities":[]}"#).await;
            assert_eq!(idle.read(&mut [0]).await.unwrap(), 0);
            assert_eq!(http.read(&mut [0]).await.unwrap(), 0);
        };
        let client = send_turn_detailed(
            &url,
            sid,
            "private-grant",
            "openai",
            "private prompt",
            None,
            Some(&native),
        );
        let ((), result) = tokio::join!(server, client);
        assert!(
            result
                .err()
                .unwrap()
                .to_string()
                .contains("turn_context.v1")
        );
    })
    .await
    .expect("waiting for the speculative GET would block the live check");
}

#[tokio::test]
async fn idle_dials_are_consumed_once_but_both_admission_checks_are_live() {
    let home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for downgrade in [false, true] {
        timeout(Duration::from_secs(6), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}",listener.local_addr().unwrap());
            let execution = ExecutionWorker::new(home.root().into());
            let (mut http, mut worker) = idle(&execution.warmup, &listener, &url).await;
            // Only the foreground binding can authorize the upgrade.
            let sid = "session-warm";
            execution.set_session_id(sid);
            let (progress, _events) = progress_channel();
            let native = NativeTurn { execution: &execution, generation: execution.generation(), local_input: None, grant_lifecycle: None, progress: &progress, interleaves: None };
            let server = async {
                let (check, upgrade) = tokio::join!(headers(&mut http), headers(&mut worker));
                anonymous(&check);
                assert!(upgrade.starts_with("post /v1/sessions/session-warm/worker "));
                assert!(upgrade.contains("x-jcode-tenant-grant: private-grant"));
                worker.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n").await.unwrap();
                // The successful idle response isn't permission to send.
                assert!(timeout(Duration::from_millis(25), http.read_u8()).await.is_err());
                reply(&mut http, if downgrade { r#"{"capabilities":[]}"# } else { SUPPORTED }).await;
                if downgrade {
                    assert_eq!(http.read(&mut [0]).await.unwrap(), 0);
                    None
                } else {
                    let turn = headers(&mut http).await;
                    assert!(turn.starts_with("post /v1/sessions/session-warm/turn "));
                    assert!(turn.contains("x-jcode-tenant-grant: private-grant"));
                    let size = turn.lines().find_map(|s| s.strip_prefix("content-length: ")).unwrap().parse::<usize>().unwrap();
                    let mut body = vec![0; size];
                    http.read_exact(&mut body).await.unwrap();
                    assert_eq!(serde_json::from_slice::<serde_json::Value>(&body).unwrap()["prompt"], "private prompt");
                    let end = serde_json::json!({"type":"end","status":"200 OK","body":r#"{"response":"ok"}"#});
                    let body = format!("data: {end}\n\n");
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n", body.len());
                    http.get_mut().write_all(head.as_bytes()).await.unwrap();
                    // No terminal event yet. Only the next anonymous pair may
                    // arrive, never another worker upgrade or another turn.
                    let next = accept_idle(&execution.warmup, &listener).await;
                    http.get_mut().write_all(body.as_bytes()).await.unwrap();
                    Some(next)
                }
            };
            let client = send_turn_detailed(&url, sid, "private-grant", "openai", "private prompt", None, Some(&native));
            let (next, result) = tokio::join!(server, client);
            if downgrade {
                assert!(result.err().unwrap().to_string().contains("turn_context.v1"));
                assert!(execution.warmup.0.lock().unwrap().attempt.is_none());
            } else {
                assert_eq!(result.unwrap().response, "ok");
                assert!(next.is_some());
                execution.warmup.replenish(&url, None, "openai");
                let ready = execution.warmup.take(&url);
                assert!(ready.turn.is_some() && ready.worker.is_some());
                let spent = execution.warmup.take(&url);
                assert!(spent.turn.is_none() && spent.worker.is_none());
            }
            assert!(timeout(Duration::from_millis(25), listener.accept()).await.is_err());
        }).await.expect("preflight required an extra connection, or the turn stalled");
    }
}

#[tokio::test]
async fn activity_after_a_long_stream_refreshes_nearly_expired_connections() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let warmup = Warmup::default();
    let (mut http, mut worker) = timeout(Duration::from_secs(5), idle(&warmup, &listener, &url))
        .await
        .unwrap();
    tokio::time::pause();
    tokio::time::advance(LIFETIME - MIN_REMAINING + Duration::from_secs(1)).await;
    tokio::time::resume();
    warmup.replenish(&url, None, "openai");
    timeout(Duration::from_secs(5), async {
        let _replacement = accept_idle(&warmup, &listener).await;
        assert_eq!(worker.read(&mut [0]).await.unwrap(), 0);
        assert_eq!(http.read(&mut [0]).await.unwrap(), 0);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn early_health_cannot_authorize_a_later_upgrade_or_replacement() {
    let home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for stale in [false, true] {
        timeout(Duration::from_secs(6), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let execution = ExecutionWorker::new(home.root().into());
            let (mut http, mut worker) = idle(&execution.warmup, &listener, &url).await;
            let sid = "session-recheck";
            execution.set_session_id(sid);
            let (progress, _events) = progress_channel();
            let native = NativeTurn {
                execution: &execution,
                generation: execution.generation(),
                local_input: None,
                grant_lifecycle: None,
                progress: &progress,
                interleaves: None,
            };
            let server = async {
                let (check, upgrade) = tokio::join!(headers(&mut http), headers(&mut worker));
                anonymous(&check);
                assert!(upgrade.starts_with("post /v1/sessions/session-recheck/worker "));
                reply(&mut http, SUPPORTED).await;
                assert!(timeout(Duration::from_millis(50), http.read_u8()).await.is_err());
                if stale {
                    drop(worker);
                    worker = BufReader::new(listener.accept().await.unwrap().0);
                    let replacement = headers(&mut worker).await;
                    assert!(replacement.starts_with("post /v1/sessions/session-recheck/worker "));
                    assert!(replacement.contains("x-jcode-tenant-grant: private-grant"));
                }
                worker.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n").await.unwrap();
                anonymous(&headers(&mut http).await);
                reply(&mut http, r#"{"capabilities":[]}"#).await;
                assert_eq!(http.read(&mut [0]).await.unwrap(), 0);
            };
            let client = send_turn_detailed(&url, sid, "private-grant", "openai", "private prompt", None, Some(&native));
            let ((), result) = tokio::join!(server, client);
            assert!(result.err().unwrap().to_string().contains("turn_context.v1"));
            assert!(timeout(Duration::from_millis(25), listener.accept()).await.is_err());
        }).await.expect("late upgrade did not trigger a new capability gate");
    }
}

#[tokio::test]
async fn wrong_origin_expiry_and_abandonment_cannot_reuse_idle_sockets() {
    for expire in [false, true] {
        timeout(LIFETIME + Duration::from_secs(5), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let warmup = Warmup::default();
            warmup.replenish(&url, None, "openai");
            assert!(warmup.0.lock().unwrap().attempt.is_none());
            let (mut http, mut worker) = idle(&warmup, &listener, &url).await;
            if expire {
                tokio::time::pause();
                tokio::time::advance(LIFETIME + Duration::from_secs(1)).await;
                tokio::time::resume();
            }
            let cold = warmup.take(if expire { &url } else { "http://other.invalid" });
            assert!(cold.worker.is_none() && cold.turn.is_none());
            assert_eq!(worker.read(&mut [0]).await.unwrap(), 0);
            assert_eq!(http.read(&mut [0]).await.unwrap(), 0);
        })
        .await
        .unwrap();
    }
}
