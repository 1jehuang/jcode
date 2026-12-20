use super::*;
use reqwest::{Client, StatusCode};

#[tokio::test]
async fn reads_and_refreshes_use_only_the_granted_tenant_and_provider() -> Result<()> {
    let signer = TenantGrantSigner::new(SecretString::new("fixture-signer"));
    let vault = TenantSecretVault::new();
    let tenants = [TenantId::remote("first")?, TenantId::remote("second")?];
    for tenant in &tenants {
        for slot in ["anthropic", "anthropic#2", "openai", "openai#2"] {
            vault.insert(
                tenant,
                slot,
                SecretString::new(format!("fixture-{}-{slot}", tenant.as_key())),
            );
        }
    }
    let proxy = AuthProxyServer::start(
        "127.0.0.1:0".parse()?,
        "127.0.0.1:1".parse()?,
        signer.clone(),
        vault,
    )
    .await?;
    let client = Client::builder().no_proxy().build()?;
    let url = format!("http://{}/v1/vault/credential", proxy.addr());
    for refresh in [false, true] {
        let request = |grant: &SecretString| {
            let req = if refresh {
                client
                    .post(format!("{url}/refresh"))
                    .json(&serde_json::json!({"rejected_secret": "old"}))
            } else {
                client.get(&url)
            };
            req.header(GRANT_HEADER, grant.expose())
        };
        for tenant in &tenants {
            let grant = signer.issue(tenant, "anthropic", 60);
            for header in [None, Some("anthropic"), Some("anthropic#2")] {
                let mut req = request(&grant);
                if let Some(slot) = header {
                    req = req.header(PROVIDER_HEADER, slot);
                }
                let response = req.send().await?;
                assert_eq!(response.status(), StatusCode::OK);
                let expected = format!(
                    "fixture-{}-{}",
                    tenant.as_key(),
                    header.unwrap_or("anthropic")
                );
                assert_eq!(
                    response.json::<serde_json::Value>().await?["secret"],
                    expected
                );
            }
            for slot in [
                "openai",
                "openai#2",
                "anthropic-other",
                "anthropic#1",
                "anthropic#02",
                "anthropic#+2",
                "anthropic#2#3",
                "anthropic#invalid",
            ] {
                let response = request(&grant).header(PROVIDER_HEADER, slot).send().await?;
                assert_eq!(response.status(), StatusCode::FORBIDDEN, "{slot}");
                assert!(!response.text().await?.contains("fixture-"));
            }
            let pinned = signer.issue(tenant, "anthropic#2", 60);
            for req in [
                request(&pinned).header(PROVIDER_HEADER, "anthropic"),
                request(&grant).header(GRANT_HEADER, pinned.expose()),
                request(&grant)
                    .header(PROVIDER_HEADER, "openai")
                    .header(PROVIDER_HEADER, "anthropic"),
            ] {
                assert_eq!(req.send().await?.status(), StatusCode::FORBIDDEN);
            }
            let missing = request(&grant).header(PROVIDER_HEADER, "anthropic#3");
            assert_eq!(missing.send().await?.status(), StatusCode::NOT_FOUND);
        }
    }
    Ok(())
}
