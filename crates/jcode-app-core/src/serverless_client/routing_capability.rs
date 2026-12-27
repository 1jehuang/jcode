//! Fail closed against gateways that silently discard account-routing policy.
use super::*;

pub(super) async fn require_routing_capability(
    client: &reqwest::Client,
    gateway_url: &str,
) -> Result<()> {
    let url = format!("{}/health", gateway_url.trim_end_matches('/'));
    let response = client
        .get(&url)
        .send()
        .await
        .context("could not verify serverless account routing support")?;
    anyhow::ensure!(
        response.status().is_success(),
        "Serverless gateway cannot verify account routing support. Update the gateway before uploading credentials."
    );
    let health: serde_json::Value = response
        .json()
        .await
        .context("invalid serverless account routing capability response")?;
    anyhow::ensure!(
        health
            .get("capabilities")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|capabilities| capabilities
                .iter()
                .any(|capability| capability.as_str() == Some("account_routing.v1"))),
        "Serverless gateway does not support account routing policy (account_routing.v1). Update the gateway before uploading credentials."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn routing_exchange_rejects_legacy_or_malformed_health_before_upload() {
        let _runtime = crate::serverless_client::test_runtime();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for response in [
            r#"{"status":"ok"}"#,
            r#"{"capabilities":[]}"#,
            r#"{"capabilities":"account_routing.v1"}"#,
            "not json",
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let response = response.to_owned();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buffer = [0; 4096];
                let n = socket.read(&mut buffer).await.unwrap();
                let request = std::str::from_utf8(&buffer[..n]).unwrap();
                assert!(
                    request.starts_with("GET /health "),
                    "credentials must not be uploaded before capability validation"
                );
                assert!(!request.contains("private-account-token"));
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).as_bytes()).await.unwrap();
            });
            let error = exchange_grant_with_routing(
                &url,
                "private-account-token",
                "anthropic",
                HashMap::new(),
                Some(jcode_provider_core::VaultRoutingManifest::default()),
            )
            .await
            .unwrap_err()
            .to_string();
            assert!(error.contains("account routing"), "{error}");
            server.await.unwrap();
        }
    }
}
