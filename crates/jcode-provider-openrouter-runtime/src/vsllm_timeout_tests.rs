use super::*;

#[test]
fn stalled_vsllm_channels_have_bounded_waits_for_named_and_builtin_profiles() {
    let configured = std::time::Duration::from_secs(300);
    assert_eq!(
        endpoint_idle_timeout("https://vsllm.cc/v1", configured).as_secs(),
        60
    );
    assert_eq!(endpoint_attempt_limit("https://vsllm.cc/v1", 8), 2);
    assert_eq!(
        endpoint_idle_timeout("https://vsllm.cc/v1", std::time::Duration::from_secs(25)).as_secs(),
        25
    );
    for url in [
        "https://other.test/v1",
        "https://vsllm.cc.other.test/v1",
        "not a valid URL",
    ] {
        assert_eq!(endpoint_idle_timeout(url, configured), configured);
        assert_eq!(endpoint_attempt_limit(url, 8), 8);
    }
}

#[test]
fn stalled_vsllm_scope_keeps_aliases_and_lower_attempt_budgets() {
    for url in ["https://www.vsllm.cc/v1", "https://VSLLM.CC:443/v1"] {
        assert_eq!(
            endpoint_idle_timeout(url, std::time::Duration::from_secs(300)).as_secs(),
            60
        );
        assert_eq!(endpoint_attempt_limit(url, 8), 2);
        assert_eq!(endpoint_attempt_limit(url, 1), 1);
        assert_eq!(endpoint_attempt_limit(url, 0), 1);
    }
    for url in [
        "https://vsllm.cc@other.test/v1",
        "https://other.test/vsllm.cc",
        "https://vsllm.cc.other.test/v1",
    ] {
        assert_eq!(endpoint_attempt_limit(url, 8), 8);
    }
}

// A real partial SSE response, held open or cut short, stays entirely on loopback.
fn with_partial_sse(host: &str, broken: bool, check: impl FnOnce(Client, String)) {
    use std::io::{Read, Write};
    use std::time::{Duration, Instant};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let (release, released) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let server = scope.spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "local request was not received");
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err(error) => panic!("local accept: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            socket.set_write_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut request = Vec::new();
            loop {
                let mut buffer = [0; 4096];
                let count = socket.read(&mut buffer).unwrap();
                assert_ne!(count, 0);
                request.extend_from_slice(&buffer[..count]);
                assert!(request.len() < 65_536);
                if let Some(end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
                    let length: usize = headers.lines().find_map(|line| line.strip_prefix("content-length: ")).unwrap().parse().unwrap();
                    if request.len() >= end + 4 + length {
                        assert!(headers.starts_with("post /v1/chat/completions "));
                        assert!(headers.contains(&format!("host: {host}:{}", address.port())));
                        break;
                    }
                }
            }
            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n", body.len()).unwrap();
            socket.flush().unwrap();
            if !broken {
                // The sender is dropped on test unwind, so failure also releases the socket.
                let _ = released.recv_timeout(Duration::from_secs(5));
            }
        });
        let client = Client::builder()
            .no_proxy()
            .resolve(host, address)
            .build()
            .unwrap();
        check(client, format!("http://{host}:{}/v1", address.port()));
        drop(release);
        server.join().unwrap();
    });
}

#[test]
fn stalled_vsllm_real_sse_uses_endpoint_idle_cap_and_lower_timeout() {
    use crate::tests::{ENV_LOCK, EnvVarGuard};
    use std::time::Duration;
    let _lock = ENV_LOCK.lock();
    struct RestoreConfig;
    impl Drop for RestoreConfig {
        fn drop(&mut self) {
            jcode_base::config::invalidate_config_cache();
        }
    }
    for (host, configured, expected) in [
        ("vsllm.cc", 300, 60),
        ("www.vsllm.cc", 1, 1),
        ("unrelated.test", 90, 90),
    ] {
        let _restore = RestoreConfig;
        let _idle = EnvVarGuard::set("JCODE_STREAM_IDLE_TIMEOUT_SECS", configured.to_string());
        jcode_base::config::invalidate_config_cache();
        assert_eq!(
            jcode_base::provider::stream_idle_timeout().as_secs(),
            configured
        );
        with_partial_sse(host, false, |client, base| {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                let (tx, mut rx) = mpsc::channel(64);
                let mut request = serde_json::json!({"model":"fixture", "messages":[], "stream":true});
                let mut spend = AttemptUsage::default();
                let work = stream_response(client, base, ProviderAuth::None { label: "fixture".into() }, false, "idle-fixture", &mut request, false, false, tx, Arc::new(Mutex::new(None)), "fixture".into(), false, &mut spend);
                tokio::pin!(work);
                loop {
                    tokio::select! {
                        biased;
                        event = rx.recv() => {
                            if matches!(event.unwrap().unwrap(), StreamEvent::TextDelta(text) if text == "partial") { break; }
                        }
                        result = &mut work => panic!("stream ended before partial SSE: {result:?}"),
                        _ = tokio::time::sleep(Duration::from_secs(3)) => panic!("local SSE was not parsed"),
                    }
                }
                assert!(futures::poll!(&mut work).is_pending());
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(expected - 1)).await;
                assert!(futures::poll!(&mut work).is_pending(), "idle budget ended early");
                tokio::time::advance(Duration::from_secs(1)).await;
                // Tokio rounds timer deadlines to milliseconds. Complete that final virtual tick.
                tokio::time::advance(Duration::from_millis(1)).await;
                let std::task::Poll::Ready(Err(error)) = futures::poll!(&mut work) else { panic!("idle cap was not applied at {expected}s"); };
                assert!(error.to_string().contains(&format!("no data received for {expected} seconds")), "{error:#}");
            });
        });
    }
}

#[test]
fn stalled_vsllm_real_partial_retry_uses_two_attempts_and_cancels_before_redial() {
    use std::time::Duration;
    let _lock = crate::tests::ENV_LOCK.lock();
    assert!(jcode_base::config::config().provider.max_retries > 2);
    for (host, expected) in [
        ("vsllm.cc", 2),
        (
            "unrelated.test",
            jcode_base::config::config().provider.max_retries,
        ),
    ] {
        with_partial_sse(host, true, |client, base| {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                let (tx, mut rx) = mpsc::channel(64);
                let work = run_stream_with_retries(client, base, ProviderAuth::None { label: "fixture".into() }, false, "retry-fixture".into(), serde_json::json!({"model":"fixture", "messages":[], "stream":true}), false, tx, Arc::new(Mutex::new(None)), "fixture".into(), false, None);
                tokio::pin!(work);
                let mut partial = false;
                loop {
                    tokio::select! {
                        biased;
                        event = rx.recv() => match event.unwrap().unwrap() {
                            StreamEvent::TextDelta(text) => { assert_eq!(text, "partial"); partial = true; }
                            StreamEvent::RetryRollback { attempt, max } => {
                                assert!(partial, "rollback must follow actual partial output");
                                assert_eq!(attempt, 2);
                                assert_eq!(max, expected);
                                break;
                            }
                            _ => {}
                        },
                        () = &mut work => panic!("retry ended before rollback"),
                        _ = tokio::time::sleep(Duration::from_secs(3)) => panic!("local retry was not observed"),
                    }
                }
                // This future is only polled above; dropping it here cancels before any retry client dials.
            });
        });
    }
}
