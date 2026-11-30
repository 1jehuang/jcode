//! Wires `jcode_serverless::gateway::ServerlessGateway` to the real `Agent`
//! loop and reverse-connected `remote_exec` workers.
//!
//! A local machine behind NAT connects outbound to
//! `POST /v1/sessions/<id>/worker` (`Upgrade: jcode-exec-worker`), and turns
//! sent to `POST /v1/sessions/<id>/turn` run the full `Agent` + `Registry`
//! loop, routing workspace tools (`bash`, `read`, `write`, `edit`,
//! `apply_patch`, `agentgrep`) back over that reverse connection.

use crate::agent::Agent;
use crate::provider::Provider;
use crate::session::Session;
use crate::tool::{Registry, remote_exec};
use anyhow::Result;
use jcode_serverless::auth_proxy::TenantGrantSigner;
use jcode_serverless::gateway::{
    GatewayHandlers, ServerlessGateway, TurnExecutor, TurnRequest, TurnResult, WorkerAttachHandler,
};
use jcode_serverless::{TenantContext, TenantId};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

/// Factory that constructs the `Provider` for a given tenant and provider name.
pub type ProviderFactory =
    Arc<dyn Fn(&TenantContext, &str) -> Result<Arc<dyn Provider>> + Send + Sync>;

/// Namespace a session ID by tenant so two tenants using the same session ID
/// never collide in the shared runtime's worker pool.
pub fn scoped_session_id(tenant_id: &TenantId, session_id: &str) -> String {
    format!("{}::{}", tenant_id.as_key(), session_id)
}

/// Verifies a user's Jcode account token against `https://api.jcode.sh/v1/me`
/// (or `JCODE_API_BASE` if configured) and returns their canonical `TenantId`.
/// Any valid Jcode account (including free tier) is accepted; inference uses
/// the user's own BYOK credentials imported into `jcode-auth-proxy`.
pub fn jcode_account_verifier() -> jcode_serverless::gateway::AccountVerifier {
    let client = reqwest::Client::new();
    let api_base = std::env::var(crate::subscription_catalog::JCODE_API_BASE_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| crate::subscription_catalog::DEFAULT_JCODE_API_BASE.to_string());
    Arc::new(move |account_token| {
        let client = client.clone();
        let api_base = api_base.clone();
        Box::pin(async move {
            let me = crate::subscription_api::fetch_subscription_me_with(
                &client,
                &api_base,
                &account_token,
            )
            .await
            .map_err(|e| anyhow::anyhow!("Jcode account verification failed: {e}"))?;
            TenantId::remote(me.account_id)
        })
    })
}

/// Host-privileged tools that must never be exposed to multi-tenant serverless sessions.
pub const SERVERLESS_BLOCKED_TOOLS: &[&str] = &["selfdev", "desktop_selfdev", "debug_socket"];

/// Build a `Registry` safe for multi-tenant serverless execution (strips host-privileged
/// tools such as `selfdev`, `desktop_selfdev`, and `debug_socket`).
pub async fn serverless_registry(provider: Arc<dyn Provider>) -> Registry {
    let registry = Registry::new(provider).await;
    for tool in SERVERLESS_BLOCKED_TOOLS {
        registry.unregister(tool).await;
    }
    registry
}

/// Start a `ServerlessGateway` backed by the real `Agent` loop and
/// reverse-connected `remote_exec` workers.
pub async fn start_agent_gateway(
    bind_addr: SocketAddr,
    storage_root: PathBuf,
    proxy_endpoint: String,
    signer: TenantGrantSigner,
    provider_factory: ProviderFactory,
) -> Result<ServerlessGateway> {
    let worker_attach: WorkerAttachHandler = Arc::new(|ctx, session_id, stream, workdir| {
        Box::pin(async move {
            let scoped = scoped_session_id(&ctx.tenant_id, &session_id);
            let (read_half, write_half) = stream.into_split();
            remote_exec::attach_session_worker_stream(
                scoped,
                read_half,
                write_half,
                workdir.map(PathBuf::from),
            )
            .await;
        })
    });

    let turn_executor: TurnExecutor = Arc::new(move |ctx, session_id, req: TurnRequest| {
        let provider_factory = Arc::clone(&provider_factory);
        Box::pin(async move {
            let scoped = scoped_session_id(&ctx.tenant_id, &session_id);
            let provider = provider_factory(&ctx, &req.provider)?;
            let registry = serverless_registry(Arc::clone(&provider)).await;
            let mut session = Session::create(None, Some(format!("serverless:{session_id}")));
            session.id = scoped;
            let mut agent = Agent::new_with_session(provider, registry, session, None);
            let response = agent.run_once_capture(&req.prompt).await?;
            Ok(TurnResult { response })
        })
    });

    let admin_token = std::env::var("JCODE_ADMIN_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(jcode_serverless::SecretString::new);

    ServerlessGateway::start_with_handlers(
        bind_addr,
        storage_root,
        proxy_endpoint,
        signer,
        GatewayHandlers {
            turn_executor: Some(turn_executor),
            worker_attach: Some(worker_attach),
            account_verifier: Some(jcode_account_verifier()),
            admin_token,
            max_turns_per_minute: None,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{Message, StreamEvent, ToolDefinition};
    use crate::provider::EventStream;
    use async_trait::async_trait;
    use futures::stream;
    use jcode_serverless::SecretString;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    /// Mock provider that on turn 1 invokes `write` to create `marker.txt`,
    /// and on turn 2 echoes the tool result back as the assistant's reply.
    struct WriteToolProvider {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl Provider for WriteToolProvider {
        async fn complete(
            &self,
            messages: &[Message],
            _tools: &[ToolDefinition],
            _system: &str,
            _resume_session_id: Option<&str>,
        ) -> Result<EventStream> {
            let step = self.calls.fetch_add(1, Ordering::SeqCst);
            let events: Vec<Result<StreamEvent>> = if step == 0 {
                vec![
                    Ok(StreamEvent::ToolUseStart {
                        id: "call_write_1".to_string(),
                        name: "write".to_string(),
                    }),
                    Ok(StreamEvent::ToolInputDelta(
                        serde_json::json!({
                            "file_path": "marker.txt",
                            "content": "hello from reverse worker"
                        })
                        .to_string(),
                    )),
                    Ok(StreamEvent::ToolUseEnd),
                    Ok(StreamEvent::MessageEnd {
                        stop_reason: Some("tool_use".to_string()),
                    }),
                ]
            } else {
                let last_text = format!("done after {} messages", messages.len());
                vec![
                    Ok(StreamEvent::TextDelta(last_text)),
                    Ok(StreamEvent::MessageEnd {
                        stop_reason: Some("end_turn".to_string()),
                    }),
                ]
            };
            Ok(Box::pin(stream::iter(events)))
        }

        fn name(&self) -> &str {
            "mock-serverless"
        }

        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(Self {
                calls: AtomicUsize::new(self.calls.load(Ordering::SeqCst)),
            })
        }
    }

    #[tokio::test]
    async fn gateway_turn_routes_agent_tools_over_reverse_connected_worker() {
        let storage_dir = tempfile::tempdir().unwrap();
        let local_workspace = tempfile::tempdir().unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("reverse-worker-e2e-key"));
        let tenant = TenantId::remote("tenant-local").unwrap();
        let grant = signer.issue(&tenant, "anthropic", 60);

        let provider_factory: ProviderFactory = Arc::new(|_ctx, _provider| {
            Ok(Arc::new(WriteToolProvider {
                calls: AtomicUsize::new(0),
            }))
        });

        let gw = start_agent_gateway(
            "127.0.0.1:0".parse().unwrap(),
            storage_dir.path().to_path_buf(),
            "http://127.0.0.1:8787".to_string(),
            signer,
            provider_factory,
        )
        .await
        .unwrap();

        // 1. Local machine connects outbound to the remote gateway as the exec-worker.
        let gw_addr = gw.addr().to_string();
        let grant_str = grant.expose().to_string();
        let ws_path = local_workspace.path().to_path_buf();
        let worker_task = tokio::spawn(async move {
            let _ = remote_exec::connect_worker_to_gateway(
                &gw_addr,
                "s-reverse",
                &grant_str,
                Some(&ws_path),
            )
            .await;
        });

        // Wait briefly for the reverse worker handshake to register.
        let scoped = scoped_session_id(&tenant, "s-reverse");
        for _ in 0..50 {
            if remote_exec::has_remote_worker(&scoped) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            remote_exec::has_remote_worker(&scoped),
            "reverse worker did not attach"
        );

        // 2. Send a live turn to /v1/sessions/s-reverse/turn.
        let body = r#"{"prompt":"create marker.txt","provider":"anthropic"}"#;
        let mut sock = TcpStream::connect(gw.addr()).await.unwrap();
        let req = format!(
            "POST /v1/sessions/s-reverse/turn HTTP/1.1\r\nHost: localhost\r\n{}: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            jcode_serverless::auth_proxy::GRANT_HEADER,
            grant.expose(),
            body.len()
        );
        sock.write_all(req.as_bytes()).await.unwrap();
        sock.flush().await.unwrap();
        let mut resp = String::new();
        sock.read_to_string(&mut resp).await.unwrap();

        assert!(resp.contains("200 OK"), "unexpected gateway response: {resp}");
        assert!(
            resp.contains("done after"),
            "expected agent reply in response: {resp}"
        );

        // 3. Verify the tool actually ran on the local machine's workspace!
        let written = std::fs::read_to_string(local_workspace.path().join("marker.txt")).unwrap();
        assert_eq!(written, "hello from reverse worker");

        remote_exec::unregister_session_worker(&scoped).await;
        worker_task.abort();
    }

    #[tokio::test]
    async fn multi_tenant_concurrent_reverse_workers_and_turns_are_strictly_isolated() {
        let storage_dir = tempfile::tempdir().unwrap();
        let ws_a = tempfile::tempdir().unwrap();
        let ws_b = tempfile::tempdir().unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("multi-tenant-e2e-key"));
        let tenant_a = TenantId::remote("tenant-alpha").unwrap();
        let tenant_b = TenantId::remote("tenant-beta").unwrap();
        let grant_a = signer.issue(&tenant_a, "anthropic", 60);
        let grant_b = signer.issue(&tenant_b, "anthropic", 60);

        struct TenantTaggedWriteProvider {
            tenant: String,
            calls: AtomicUsize,
        }

        #[async_trait]
        impl Provider for TenantTaggedWriteProvider {
            async fn complete(
                &self,
                _messages: &[Message],
                _tools: &[ToolDefinition],
                _system: &str,
                _resume_session_id: Option<&str>,
            ) -> Result<EventStream> {
                let step = self.calls.fetch_add(1, Ordering::SeqCst);
                let events: Vec<Result<StreamEvent>> = if step == 0 {
                    vec![
                        Ok(StreamEvent::ToolUseStart {
                            id: format!("call_{}", self.tenant),
                            name: "write".to_string(),
                        }),
                        Ok(StreamEvent::ToolInputDelta(
                            serde_json::json!({
                                "file_path": "tenant.txt",
                                "content": format!("owned-by-{}", self.tenant)
                            })
                            .to_string(),
                        )),
                        Ok(StreamEvent::ToolUseEnd),
                        Ok(StreamEvent::MessageEnd {
                            stop_reason: Some("tool_use".to_string()),
                        }),
                    ]
                } else {
                    vec![
                        Ok(StreamEvent::TextDelta(format!("ok-{}", self.tenant))),
                        Ok(StreamEvent::MessageEnd {
                            stop_reason: Some("end_turn".to_string()),
                        }),
                    ]
                };
                Ok(Box::pin(stream::iter(events)))
            }

            fn name(&self) -> &str {
                "mock-multi-tenant"
            }

            fn fork(&self) -> Arc<dyn Provider> {
                Arc::new(Self {
                    tenant: self.tenant.clone(),
                    calls: AtomicUsize::new(self.calls.load(Ordering::SeqCst)),
                })
            }
        }

        let provider_factory: ProviderFactory = Arc::new(|ctx, _provider| {
            Ok(Arc::new(TenantTaggedWriteProvider {
                tenant: ctx.tenant_id.as_key().to_string(),
                calls: AtomicUsize::new(0),
            }))
        });

        let gw = start_agent_gateway(
            "127.0.0.1:0".parse().unwrap(),
            storage_dir.path().to_path_buf(),
            "http://127.0.0.1:8787".to_string(),
            signer,
            provider_factory,
        )
        .await
        .unwrap();

        // Both tenants attach reverse workers using the SAME session ID `s-shared`.
        let gw_addr = gw.addr().to_string();
        let ga = grant_a.expose().to_string();
        let gb = grant_b.expose().to_string();
        let pa = ws_a.path().to_path_buf();
        let pb = ws_b.path().to_path_buf();
        let wa = tokio::spawn({
            let gw_addr = gw_addr.clone();
            async move {
                let _ = remote_exec::connect_worker_to_gateway(&gw_addr, "s-shared", &ga, Some(&pa))
                    .await;
            }
        });
        let wb = tokio::spawn(async move {
            let _ =
                remote_exec::connect_worker_to_gateway(&gw_addr, "s-shared", &gb, Some(&pb)).await;
        });

        let scoped_a = scoped_session_id(&tenant_a, "s-shared");
        let scoped_b = scoped_session_id(&tenant_b, "s-shared");
        for _ in 0..50 {
            if remote_exec::has_remote_worker(&scoped_a)
                && remote_exec::has_remote_worker(&scoped_b)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(remote_exec::has_remote_worker(&scoped_a));
        assert!(remote_exec::has_remote_worker(&scoped_b));

        async fn post_turn(addr: SocketAddr, grant: &str, body: &str) -> String {
            let mut sock = TcpStream::connect(addr).await.unwrap();
            let req = format!(
                "POST /v1/sessions/s-shared/turn HTTP/1.1\r\nHost: localhost\r\n{}: {grant}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                jcode_serverless::auth_proxy::GRANT_HEADER,
                body.len()
            );
            sock.write_all(req.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
            let mut resp = String::new();
            sock.read_to_string(&mut resp).await.unwrap();
            resp
        }

        let (resp_a, resp_b) = tokio::join!(
            post_turn(
                gw.addr(),
                grant_a.expose(),
                r#"{"prompt":"write A","provider":"anthropic"}"#,
            ),
            post_turn(
                gw.addr(),
                grant_b.expose(),
                r#"{"prompt":"write B","provider":"anthropic"}"#,
            ),
        );

        assert!(resp_a.contains("200 OK") && resp_a.contains("ok-tenant-alpha"), "{resp_a}");
        assert!(!resp_a.contains("tenant-beta"), "{resp_a}");
        assert!(resp_b.contains("200 OK") && resp_b.contains("ok-tenant-beta"), "{resp_b}");
        assert!(!resp_b.contains("tenant-alpha"), "{resp_b}");

        assert_eq!(
            std::fs::read_to_string(ws_a.path().join("tenant.txt")).unwrap(),
            "owned-by-tenant-alpha"
        );
        assert_eq!(
            std::fs::read_to_string(ws_b.path().join("tenant.txt")).unwrap(),
            "owned-by-tenant-beta"
        );

        remote_exec::unregister_session_worker(&scoped_a).await;
        remote_exec::unregister_session_worker(&scoped_b).await;
        wa.abort();
        wb.abort();
    }

    #[tokio::test]
    async fn serverless_gateway_never_exposes_selfdev_tools() {
        let provider: Arc<dyn Provider> = Arc::new(WriteToolProvider {
            calls: AtomicUsize::new(0),
        });
        let registry = serverless_registry(provider).await;
        let names = registry.tool_names().await;
        for blocked in SERVERLESS_BLOCKED_TOOLS {
            assert!(
                !names.iter().any(|n| n == blocked),
                "{blocked} must never be registered in serverless runtime: {names:?}"
            );
        }
    }
}
