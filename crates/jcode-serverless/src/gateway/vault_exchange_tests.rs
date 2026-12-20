use crate::auth_proxy::{AuthProxyServer, GRANT_HEADER, TenantGrantSigner, TenantSecretVault};
use crate::gateway::{GatewayHandlers, ServerlessGateway};
use crate::{SecretString, TenantId};
use anyhow::Result;
use serde_json::{Value, json};
use std::{fs, path::Path, sync::Arc, time::Duration};

struct Exchange {
    _proxy: AuthProxyServer,
    gateway: ServerlessGateway,
    signer: TenantGrantSigner,
    http: reqwest::Client,
}

impl Exchange {
    async fn start(root: &Path, vault: &TenantSecretVault) -> Result<Self> {
        let bind = "127.0.0.1:0".parse()?;
        let signer = TenantGrantSigner::new(SecretString::new("fixture-signer"));
        let proxy =
            AuthProxyServer::start(bind, "127.0.0.1:1".parse()?, signer.clone(), vault.clone())
                .await?;
        let gateway = ServerlessGateway::start_with_handlers(
            bind,
            root.into(),
            format!("http://{}", proxy.addr()),
            signer.clone(),
            GatewayHandlers {
                account_verifier: Some(Arc::new(|_| Box::pin(async { TenantId::remote("owner") }))),
                ..Default::default()
            },
        )
        .await?;
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self {
            _proxy: proxy,
            gateway,
            signer,
            http,
        })
    }

    async fn post(&self, body: &Value, status: u16) -> Result<()> {
        let url = format!("http://{}/v1/auth/exchange", self.gateway.addr());
        let response = self.http.post(url).json(body).send().await?;
        assert_eq!(response.status(), status);
        assert!(!response.headers().contains_key(GRANT_HEADER));
        let text = response.text().await?;
        assert!(!text.contains("fixture-"));
        if status == 200 {
            let reply: Value = serde_json::from_str(&text)?;
            let grant = self.signer.verify(reply["grant"].as_str().unwrap())?;
            assert_eq!((grant.0.as_str(), grant.1.as_str()), ("owner", "openai"));
        } else {
            assert!(!text.contains("\"grant\"") && !text.contains("owner:openai:"));
        }
        Ok(())
    }
}

fn routed(count: usize) -> Value {
    let mut credentials = serde_json::Map::new();
    let mut routes = Vec::new();
    let mut slot = "openai".to_owned();
    for i in 1..=count {
        credentials.insert(slot.clone(), json!(format!("fixture-access-{i}")));
        routes.push(json!({"slot":slot,"provider":"openai","account_key":format!("openai:{i}")}));
        slot = format!("openai#{}", i + 1);
    }
    let mut request = json!({"account_token":"fixture-account","provider":"openai",
        "credentials":credentials,"routing":{"version":1,"routes":routes}});
    if count > 0 {
        request["oauth_credentials"] = json!({"openai":{"provider":"openai",
            "refresh_token":"fixture-refresh","expires_at_unix_ms":4102444800000_u64}});
    }
    request
}

fn assert_primary(vault: &TenantSecretVault, upload: &Value) {
    let stored = vault.get("owner", "openai").unwrap();
    assert!(stored.expose() == upload["credentials"]["openai"].as_str().unwrap());
}

#[tokio::test]
async fn active_renewal_survives_an_access_only_snapshot_until_release() -> Result<()> {
    use crate::TenantContext;
    let dir = tempfile::tempdir()?;
    let vault = TenantSecretVault::new();
    let exchange = Exchange::start(dir.path(), &vault).await?;
    let owner = TenantId::remote("owner")?;
    let ctx = TenantContext::remote(
        owner,
        dir.path(),
        "http://unused",
        SecretString::new("fixture"),
    )?;
    let original = routed(2);
    exchange.post(&original, 200).await?;
    let route = serde_json::from_value(original["routing"]["routes"][0].clone())?;
    ctx.vault_routes().read().await?.reserve(Some(&route))?;
    let before = vault.routing_snapshot("owner");
    let mut stale = original.clone();
    stale["credentials"]["openai"] = json!("fixture-stale");
    stale["oauth_credentials"] = json!({});
    exchange.post(&stale, 409).await?;
    assert_eq!(vault.routing_snapshot("owner"), before);
    assert_primary(&vault, &original);
    assert_eq!(before["oauth_slots_v1"], json!(["openai"]));
    assert_eq!(vault.routing_snapshot("other")["oauth_slots_v1"], json!([]));
    assert!(!before.to_string().contains("fixture"));
    drop(ctx);
    exchange.post(&stale, 200).await?;
    assert_primary(&vault, &stale);
    assert_eq!(vault.routing_snapshot("owner")["oauth_slots_v1"], json!([]));
    Ok(())
}

#[tokio::test]
async fn invalid_snapshots_never_grant_or_replace_the_previous_revision() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let vault = TenantSecretVault::new();
    let exchange = Exchange::start(dir.path(), &vault).await?;
    let mut prior = routed(1);
    prior["credentials"]["openai"] = json!("fixture-prior");
    exchange.post(&prior, 200).await?;
    let before = vault.routing_snapshot("owner");
    let mut missing = routed(1);
    missing.as_object_mut().unwrap().remove("credentials");
    let mut bad = vec![missing, routed(0), routed(257)];
    for (path, value) in [
        ("/routing/version", json!(2)),
        ("/routing/routes/1/slot", json!("openai")),
        ("/routing/routes/1/slot", json!("openai#3")),
        ("/routing/routes", json!([])),
        ("/routing", Value::Null),
        ("/oauth_credentials/openai", json!("fixture-malformed")),
        ("/oauth_credentials/openai/provider", json!("anthropic")),
        ("/oauth_credentials/openai/refresh_token", json!(" ")),
        ("/oauth_credentials/openai/expires_at_unix_ms", json!(0)),
        ("/oauth_credentials/openai/extra", json!("fixture-unknown")),
    ] {
        let mut request = routed(2);
        let (parent, key) = path.rsplit_once('/').unwrap();
        request.pointer_mut(parent).unwrap()[key] = value;
        bad.push(request);
    }
    for request in bad {
        exchange.post(&request, 400).await?;
        assert_eq!(vault.routing_snapshot("owner"), before);
        assert_primary(&vault, &prior);
        assert!(vault.get("owner", "openai#2").is_none());
    }
    Ok(())
}

#[tokio::test]
async fn durable_failure_withholds_grant_and_allows_retry_and_renewal() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = dir.path().join("store");
    let displaced = dir.path().join("displaced");
    fs::create_dir(&store)?;
    let path = store.join("vault.json");
    let vault = TenantSecretVault::open(&path)?;
    let exchange = Exchange::start(dir.path(), &vault).await?;
    let renew = json!({"account_token":"fixture-account","provider":"openai"});
    let mut legacy = renew.clone();
    legacy["credentials"] = json!({"openai":"fixture-legacy"});
    exchange.post(&legacy, 200).await?;
    assert_primary(&vault, &legacy);
    let before = vault.routing_snapshot("owner");
    let durable = fs::read(&path)?;
    let update = routed(1);
    fs::rename(&store, &displaced)?;
    exchange.post(&update, 502).await?;
    assert_eq!(vault.routing_snapshot("owner"), before);
    assert_primary(&vault, &legacy);
    fs::rename(&displaced, &store)?;
    assert!(fs::read(&path)? == durable);
    exchange.post(&update, 200).await?;
    let after = vault.routing_snapshot("owner");
    assert_eq!(after["routing_revision"], 2);
    exchange.post(&renew, 200).await?;
    assert_eq!(vault.routing_snapshot("owner"), after);
    assert_primary(&vault, &update);
    Ok(())
}

#[tokio::test]
async fn a_missing_or_inconsistent_receipt_is_not_success_or_permission_to_repost() -> Result<()> {
    use super::{ImportFailure, publish};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    let request = serde_json::from_value(routed(1))?;
    let grant = SecretString::new("fixture-only");
    let dir = tempfile::tempdir()?;
    let store = crate::TenantStore::for_tenant(dir.path(), TenantId::remote("owner")?)?;
    for body in [
        "",
        "not-json",
        r#"{"providers":["openai"]}"#,
        r#"{"imported":0,"providers":["openai"]}"#,
        r#"{"imported":1,"providers":["other"]}"#,
        r#"{"imported":1,"providers":["openai","openai"]}"#,
        r#"{"imported":1,"providers":["openai","extra"]}"#,
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?.to_string();
        let proxy = async {
            let mut socket = BufReader::new(listener.accept().await?.0);
            let mut line = String::new();
            let mut length = 0;
            while socket.read_line(&mut line).await? != 0 && line != "\r\n" {
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse()?;
                }
                line.clear();
            }
            assert!(length > 0);
            socket.read_exact(&mut vec![0; length]).await?;
            if !body.is_empty() {
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        let guard = crate::gateway::vault_routes::begin_import(&store, &request)
            .await?
            .unwrap();
        let (sent, response) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(proxy, publish(&addr, &grant, &request, guard))
        })
        .await?;
        sent?;
        assert_eq!(response.unwrap_err(), ImportFailure::Unconfirmed);
    }
    assert!(
        ImportFailure::Unconfirmed
            .message()
            .contains(super::HOSTED_NO_REPLAY)
    );
    Ok(())
}
