use super::*;

pub(super) async fn respond_status(
    stream: &mut TcpStream,
    handlers: &GatewayHandlers,
    admin_token_hdr: Option<String>,
    metrics: &StdMutex<GatewayMetrics>,
    storage_root: &std::path::Path,
    proxy_endpoint: &str,
) -> Result<()> {
    if let Some(expected) = &handlers.admin_token {
        match admin_token_hdr {
            None => {
                return respond(
                    stream,
                    "401 Unauthorized",
                    "text/plain",
                    b"missing admin token",
                )
                .await;
            }
            Some(ref provided) if !ct_eq(provided.as_bytes(), expected.expose().as_bytes()) => {
                return respond(
                    stream,
                    "403 Forbidden",
                    "text/plain",
                    b"invalid admin token",
                )
                .await;
            }
            Some(_) => {}
        }
    }
    let authenticated = handlers
        .admin_token
        .as_ref()
        .is_some_and(|t| !t.expose().is_empty());
    let (mut snap, projection) = {
        let mut metrics = metrics.lock().unwrap_or_else(|e| e.into_inner());
        (
            metrics.snapshot(authenticated),
            authenticated.then(|| metrics.session_usage.projection.clone()),
        )
    };
    if let Some(projection) = projection {
        session_usage::resolutions::annotate(
            storage_root.to_path_buf(),
            projection,
            &mut snap.session_usage,
        )
        .await?;
    }
    let proxy_addr = proxy_endpoint
        .strip_prefix("http://")
        .unwrap_or(proxy_endpoint);
    if let Ok(Ok(mut proxy_sock)) =
        tokio::time::timeout(Duration::from_millis(500), TcpStream::connect(proxy_addr)).await
    {
        let req = format!(
            "GET /v1/vault/summary HTTP/1.1\r\nHost: {proxy_addr}\r\nConnection: close\r\n\r\n"
        );
        if proxy_sock.write_all(req.as_bytes()).await.is_ok() && proxy_sock.flush().await.is_ok() {
            let mut raw = String::new();
            if tokio::time::timeout(
                Duration::from_millis(500),
                proxy_sock.read_to_string(&mut raw),
            )
            .await
            .is_ok()
                && raw.starts_with("HTTP/1.1 200")
                && let Some((_, body_str)) = raw.split_once("\r\n\r\n")
                && let Ok(v) = serde_json::from_str::<serde_json::Value>(body_str)
                && let Ok(mut tenants) =
                    serde_json::from_value::<Vec<VaultTenantSummary>>(v["tenants"].clone())
            {
                // Enrich each tenant entry with their account email from disk.
                for entry in &mut tenants {
                    let meta_path = storage_root
                        .join("tenants")
                        .join(&entry.tenant_id)
                        .join("account.json");
                    if let Ok(raw) = std::fs::read_to_string(&meta_path)
                        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw)
                        && let Some(email) = v["email"].as_str()
                    {
                        entry.email = Some(email.to_string());
                    }
                }
                snap.vault = tenants;
            }
        }
    }
    let json = serde_json::to_vec(&snap)?;
    respond(stream, "200 OK", "application/json", &json).await
}
