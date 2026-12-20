//! The gateway and the single-writer vault roll separately. Only the private
//! routing response can prove that the current proxy supports slot movement.
use crate::auth_proxy::{GRANT_HEADER, TenantGrantSigner};
use crate::gateway::{GatewayHandlers, ServerlessGateway};
use crate::{SecretString, TenantContext, TenantId};
use anyhow::Result;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

fn upload(active: &str) -> Value {
    let other = if active == "openai" {
        "openai#2"
    } else {
        "openai"
    };
    json!({"account_token":"fixture", "provider":"openai",
        "credentials":{(active):"access",(other):"other"},
        "oauth_credentials":{(active):{"provider":"openai","refresh_token":"fixture-renewal","expires_at_unix_ms":4102444800000u64}},
        // An untrusted feature claim, even on both objects, must be ignored.
        "oauth_reorder_v1":true,
        "routing":{"version":1,"oauth_reorder_v1":true,"routes":[
            {"provider":"openai","slot":active,"account_key":"openai:active"},
            {"provider":"openai","slot":other,"account_key":"openai:idle"}
        ]}
    })
}

#[tokio::test]
async fn live_oauth_move_requires_private_support_until_the_last_holder_leaves() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let proxy = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", proxy.local_addr()?);
    let tenant = TenantId::remote("owner")?;
    let caller = TenantContext::remote(
        tenant.clone(),
        dir.path(),
        &endpoint,
        SecretString::new("fixture"),
    )?;
    let signer = TenantGrantSigner::new(SecretString::new("fixture-signer"));
    let gateway = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse()?,
        dir.path().into(),
        endpoint,
        signer.clone(),
        GatewayHandlers {
            account_verifier: Some(Arc::new(|_| Box::pin(async { TenantId::remote("owner") }))),
            ..Default::default()
        },
    )
    .await?;
    let url = format!("http://{}/v1/auth/exchange", gateway.addr());
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(4))
        .build()?;
    let mut active = Some(caller);
    let same = upload("openai");
    let moved = upload("openai#2");
    let route = serde_json::from_value(same["routing"]["routes"][0].clone())?;
    active
        .as_ref()
        .unwrap()
        .vault_routes()
        .read()
        .await?
        .reserve(Some(&route))?;
    let old = json!({"routing_revision":1,"routing":same["routing"]});
    let mut upgraded = old.clone();
    upgraded["oauth_reorder_v1"] = true.into();
    let mut renewable = upgraded.clone();
    renewable["oauth_slots_v1"] = json!(["openai"]);
    let mut access_only = upgraded.clone();
    access_only["oauth_slots_v1"] = json!(["openai#2"]);
    let mut inconsistent = upgraded.clone();
    inconsistent["oauth_slots_v1"] = json!(["openai#3"]);
    let omit = |mut upload: Value| {
        upload.as_object_mut().unwrap().remove("oauth_credentials");
        // A client cannot attest that the stored login has no renewal.
        upload["oauth_slots_v1"] = json!([]);
        upload
    };
    let incomplete = omit(same.clone());
    let incomplete_move = omit(moved.clone());
    let mut ambiguous = upgraded.clone();
    ambiguous["routing"]["routes"][1]["account_key"] = json!("openai:active");
    let malformed = json!({"routing":same["routing"]});
    for (held, upload, policy, status) in [
        (true, &incomplete, &old, 409),
        (true, &incomplete_move, &upgraded, 409),
        (true, &incomplete, &renewable, 409),
        (true, &incomplete_move, &renewable, 409),
        (true, &incomplete, &inconsistent, 503),
        (true, &incomplete_move, &access_only, 200),
        (true, &incomplete, &access_only, 200),
        (true, &moved, &old, 409),
        (true, &same, &old, 200),
        (true, &moved, &malformed, 503),
        (true, &moved, &ambiguous, 503),
        (true, &moved, &upgraded, 200),
        (false, &moved, &old, 200),
        (false, &incomplete, &renewable, 200),
    ] {
        if !held {
            drop(active.take());
        }
        let mut reads = 0;
        let mut writes = 0;
        let serve = async {
            loop {
                let mut stream = BufReader::new(proxy.accept().await.unwrap().0);
                let mut request = String::new();
                stream.read_line(&mut request).await.unwrap();
                let mut length = 0;
                let mut authorized = false;
                loop {
                    let mut line = String::new();
                    assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    let (name, value) = line.split_once(':').unwrap();
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                    if name.eq_ignore_ascii_case(GRANT_HEADER) {
                        let (owner, provider) = signer.verify(value.trim()).unwrap();
                        authorized = owner == tenant.as_key() && provider == "openai";
                    }
                }
                assert!(authorized);
                let reply = if request.starts_with("GET /v1/vault/routing ") {
                    reads += 1;
                    policy.to_string()
                } else {
                    assert!(request.starts_with("POST /v1/vault/import "));
                    assert!(length > 0 && length < 8192);
                    stream.read_exact(&mut vec![0; length]).await.unwrap();
                    writes += 1;
                    json!({"imported":2,"providers":["openai","openai#2"]}).to_string()
                };
                let frame = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{reply}",
                    reply.len()
                );
                stream.write_all(frame.as_bytes()).await.unwrap();
            }
        };
        let response = tokio::select! {
            result = http.post(&url).json(upload).send() => result?,
            _ = serve => unreachable!(),
        };
        assert_eq!(response.status(), status);
        assert_eq!(
            (reads, writes),
            (usize::from(held), usize::from(status == 200))
        );
        if status != 200 {
            let body = response.text().await?;
            assert!(body.contains("No credentials changed"));
            assert!(
                !body.contains("openai:") && !body.contains("fixture") && !body.contains("grant")
            );
        }
    }
    Ok(())
}
