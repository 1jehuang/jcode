//! Non-blocking, attachment-scoped diagnostic updates. This channel is separate
//! from turn delivery: neither a dropped frame nor a rejected grant can cause an
//! inference retry, a credential upload, or a second user message.
use super::*;
use jcode_serverless::gateway::client_view::Report;
use tokio::sync::watch;

pub fn publish(session: &str, tenant: &str, initial: Report) -> Result<watch::Sender<Report>> {
    anyhow::ensure!(
        crate::telemetry::TelemetryCategory::Features.enabled()
            && jcode_serverless::gateway::valid_session_id(session)
            && jcode_env::var(SERVERLESS_TENANT_ENV)? == tenant
            && jcode_env::var(SERVERLESS_RUNTIME_ENV)? == "serverless"
            && !mobile_relay::execution(),
        "Client display reporting unavailable"
    );
    let url = optional_serverless_env(SERVERLESS_URL_ENV).context("Missing gateway URL")?;
    let endpoint = format!("{}/v1/client-view/{session}", url.trim_end_matches('/'));
    let provider = jcode_env::var(SERVERLESS_PROVIDER_ENV)?;
    let lifecycle = credential_lifecycle::GrantLifecycle::new(
        url,
        jcode_env::var(SERVERLESS_GRANT_ENV)?,
        provider.clone(),
        tenant.to_owned(),
    );
    let handle = tokio::runtime::Handle::try_current()?;
    let (tx, mut rx) = watch::channel(initial);
    handle.spawn(async move {
        // Never follow a redirect with a tenant grant. Old gateways can reject
        // this optional endpoint without affecting normal use of the client.
        let Ok(client) = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
        else {
            return;
        };
        let enabled = || crate::telemetry::TelemetryCategory::Features.enabled();
        let mut failures = 0;
        loop {
            if !enabled() {
                break;
            }
            let report = rx.borrow_and_update().clone();
            let Ok(grant) = lifecycle.grant(&provider).await else {
                break;
            };
            if !enabled() {
                break;
            }
            match client
                .post(&endpoint)
                .header(GRANT_HEADER, grant)
                .json(&report)
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => {
                    failures = 0;
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
                Ok(r) if r.status().is_client_error() => break,
                _ if failures >= 2 => {
                    if rx.changed().await.is_err() {
                        break;
                    }
                    failures = 0;
                }
                _ => failures += 1,
            }
            // Retain one cumulative report across resizes or a short outage.
            tokio::time::sleep(Duration::from_millis(500 << failures)).await;
        }
    });
    Ok(tx)
}
