//! Explicit Stop forwarding, independent of the relay request's lifetime.
use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio_util::sync::CancellationToken;

pub(super) struct Registration {
    _guard: crate::turn_cancel_registry::remote::RemoteCancelGuard,
    stop: CancellationToken,
}

impl Registration {
    pub(super) fn cancelled(&self) -> bool {
        self.stop.is_cancelled()
    }

    pub(super) async fn stopped(&self) {
        self.stop.cancelled().await;
    }
}

pub(super) fn register(
    gateway_url: &str,
    session_id: &str,
    grant: &str,
    turn_id: &str,
    renewal: Option<(&credential_lifecycle::GrantLifecycle, &str)>,
) -> Registration {
    let url = format!(
        "{}/v1/sessions/{session_id}/turns/{turn_id}/cancel",
        gateway_url.trim_end_matches('/')
    );
    // Capture the original gateway's transport policy, not the session URL
    // or the turn's connection pool. Most turns never need a Stop client.
    let client = {
        let gateway = gateway_url.to_owned();
        move || build_client(&gateway, None)
    };
    let grant = grant.to_string();
    let renewal = renewal.map(|(grants, provider)| (grants.clone(), provider.to_owned()));
    let fired = AtomicBool::new(false);
    let stop = CancellationToken::new();
    let signal = stop.clone();
    let guard = crate::turn_cancel_registry::remote::register_with_delivery(
        session_id,
        Arc::new(move || {
            if fired.swap(true, Ordering::AcqRel) {
                return None;
            }
            signal.cancel();
            let Ok(runtime) = tokio::runtime::Handle::try_current() else {
                crate::logging::warn(
                    "Remote cancellation unconfirmed: no runtime to forward Stop.",
                );
                return None;
            };
            let client = client.clone();
            let grant = grant.clone();
            let renewal = renewal.clone();
            let url = url.clone();
            Some(runtime.spawn(async move {
                // The local streaming task may be aborted immediately after
                // Stop. Bound the read-only grant exchange and the single
                // cancel POST together, independent of that task's lifetime.
                let send = async {
                    let client = client()?;
                    let grant = match renewal {
                        Some((grants, provider)) => grants.stop_grant(&provider, grant).await?,
                        None => grant,
                    };
                    let response = client.post(url).header(GRANT_HEADER, grant).send().await?;
                    Ok::<_, anyhow::Error>(response.status())
                };
                match tokio::time::timeout(Duration::from_secs(5), send).await {
                    Ok(Ok(status)) if status.is_success() => {
                        return status == reqwest::StatusCode::ACCEPTED;
                    }
                    Ok(Ok(status)) => crate::logging::warn(&format!(
                        "Remote turn cancellation rejected: {status}"
                    )),
                    // Errors may include a private turn URL or an exchange body.
                    Ok(Err(_)) | Err(_) => crate::logging::warn(
                        "Remote cancellation unconfirmed. Check whether the turn is still running.",
                    ),
                }
                false
            }))
        }),
    );
    Registration {
        _guard: guard,
        stop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jcode_serverless::auth_proxy::TenantGrantSigner;
    use jcode_serverless::gateway::{
        GatewayHandlers, ServerlessGateway, TurnContext, TurnExecutor,
    };
    use jcode_serverless::{SecretString, TenantId};

    struct Dropped(Arc<tokio::sync::Notify>);
    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.notify_one();
        }
    }

    #[tokio::test]
    async fn one_shot_stop_waits_for_the_exact_post_and_only_reports_acceptance_once() {
        use crate::turn_cancel_registry::remote::fire_and_wait;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        for (status, accepted) in [
            ("202 Accepted", true),
            ("503 Unavailable", false),
            ("200 OK", false),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let session = "stop_delivery";
            let cancel = register(&url, session, "test-grant", "turn-1", None);
            let send = fire_and_wait(session);
            tokio::pin!(send);
            let handshake = async {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    assert!(request.len() < 8192);
                    request.push(socket.read_u8().await.unwrap());
                }
                let request = String::from_utf8(request).unwrap();
                assert!(request.starts_with(
                    "POST /v1/sessions/stop_delivery/turns/turn-1/cancel HTTP/1.1\r\n"
                ));
                assert!(
                    request
                        .lines()
                        .any(|s| s.eq_ignore_ascii_case(&format!("{GRANT_HEADER}: test-grant")))
                );
                socket
            };
            let mut socket = tokio::select! {
                _ = &mut send => panic!("reported delivery before acknowledgement"),
                socket = handshake => socket,
            };
            assert!(cancel.cancelled());
            assert!(!fire_and_wait(session).await, "duplicate Stop");
            drop(cancel);
            socket
                .write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n").as_bytes())
                .await
                .unwrap();
            assert_eq!(send.await, accepted);
            assert!(!fire_and_wait(session).await);
        }
    }

    #[tokio::test]
    async fn stop_before_callback_registration_never_submits_remote_turn() {
        let _runtime = crate::serverless_client::test_runtime();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let signal = crate::agent::InterruptSignal::new();
        let _guard =
            crate::turn_cancel_registry::register_active_turn("pre-stopped", signal.clone());
        signal.fire();
        let error = tokio::time::timeout(
            Duration::from_secs(1),
            send_turn(
                &url,
                "pre-stopped",
                "grant",
                "anthropic",
                "must not execute",
            ),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("cancelled before remote submission")
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn explicit_session_stop_cancels_gateway_executor_and_checkpoint() {
        let _runtime = crate::serverless_client::test_runtime();
        let root = tempfile::tempdir().unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("cancel-regression"));
        let tenant = TenantId::remote("cancel-tenant").unwrap();
        let grant = signer.issue(&tenant, "anthropic", 60);
        let started = Arc::new(tokio::sync::Notify::new());
        let dropped = Arc::new(tokio::sync::Notify::new());
        let signal_start = Arc::clone(&started);
        let signal_drop = Arc::clone(&dropped);
        let executor: TurnExecutor = Arc::new(move |_, _, _| {
            let started = Arc::clone(&signal_start);
            let dropped = Arc::clone(&signal_drop);
            Box::pin(async move {
                let _drop = Dropped(dropped);
                started.notify_one();
                std::future::pending().await
            })
        });
        let gateway = ServerlessGateway::start_with_handlers(
            "127.0.0.1:0".parse().unwrap(),
            root.path().to_path_buf(),
            "http://127.0.0.1:1".into(),
            signer,
            GatewayHandlers {
                turn_executor: Some(executor),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let url = format!("http://{}", gateway.addr());
        let request_grant = grant.expose().to_string();
        let turn = tokio::spawn(async move {
            send_turn_with_context(
                &url,
                "cancel-session",
                &request_grant,
                "anthropic",
                "run",
                Some(TurnContext {
                    tool_scope: None,
                    jarvis: None,
                    worker_owns_loop: false,
                    worker_handles_tools: false,
                    inference_binding: None,
                    feedback_enabled: false,
                    supports_inline_html: false,
                    submitting_client_env: None,
                    route: None,
                    account_quota: Default::default(),
                    allow_account_failover: false,
                    allow_model_fallback: None,
                    retry_recoverable_rate_limits: false,
                    reasoning_effort: None,
                    history: Vec::new(),
                    system: None,
                    current_message: None,
                }),
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .unwrap();
        let control = crate::server::SessionControlHandle::cancel_only(
            "cancel-session",
            Default::default(),
            crate::agent::InterruptSignal::new(),
        );
        control.request_cancel();
        // The forwarding request survives even if the local turn task is
        // immediately aborted, just like server cancel's cooperative timeout.
        turn.abort();
        let _ = turn.await;
        tokio::time::timeout(Duration::from_secs(5), dropped.notified())
            .await
            .unwrap();
        let store = jcode_serverless::TenantStore::for_tenant(root.path(), tenant).unwrap();
        let checkpoint: serde_json::Value = serde_json::from_slice(
            &store
                .read_scoped("sessions/cancel-session.checkpoint.json")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            checkpoint["unfinished"], false,
            "stopped turns must not resume on runtime restart"
        );
        assert!(checkpoint.get("pending_dispatch").is_none());
        assert!(checkpoint.get("in_flight").is_none());
    }
}
