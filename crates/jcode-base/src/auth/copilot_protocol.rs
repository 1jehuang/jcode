//! Captured-host Copilot authentication and catalog HTTP requests.
use super::*;

/// Maximum attempts for the Copilot token exchange when GitHub returns a
/// transient 5xx (e.g. a 502 from a bad gateway).
const TOKEN_EXCHANGE_MAX_ATTEMPTS: u32 = 5;

/// Backoff delay (milliseconds) before retry attempt `attempt` (1-based count
/// of completed attempts). Exponential: 500ms, 1s, 2s, capped at 4s.
pub(crate) fn token_exchange_backoff_ms(attempt: u32) -> u64 {
    let base: u64 = 500;
    base.saturating_mul(1u64 << attempt.saturating_sub(1).min(6))
        .min(4_000)
}

/// Whether an HTTP status from the token exchange is worth retrying.
pub(crate) fn token_exchange_retryable_status(status: u16) -> bool {
    (500..600).contains(&status)
}

/// Exchange a GitHub OAuth token for a short-lived Copilot API bearer token.
///
/// GitHub's token service occasionally returns transient 5xx responses
/// (see issue #548); those are retried with exponential backoff before
/// failing. 4xx responses (bad/unauthorized token) fail immediately.
pub async fn exchange_github_token(
    client: &reqwest::Client,
    github_token: &str,
) -> Result<CopilotApiToken> {
    exchange_github_token_with_endpoints(client, github_token, &CopilotEndpoints::load()?).await
}

pub async fn exchange_github_token_with_endpoints(
    client: &reqwest::Client,
    github_token: &str,
    endpoints: &CopilotEndpoints,
) -> Result<CopilotApiToken> {
    let mut attempt: u32 = 0;
    loop {
        attempt += 1;
        let resp = client
            .get(&endpoints.token_url)
            .header("Authorization", format!("Token {}", github_token))
            .header("User-Agent", EDITOR_VERSION)
            .header("Editor-Version", EDITOR_VERSION)
            .header("Editor-Plugin-Version", EDITOR_PLUGIN_VERSION)
            .header("Accept", "application/json")
            .send()
            .await
            .context("Failed to exchange GitHub token for Copilot token")?;

        let status = resp.status();
        if status.is_success() {
            let token_resp: CopilotTokenResponse = resp
                .json()
                .await
                .context("Failed to parse Copilot token response")?;
            anyhow::ensure!(
                !token_resp.token.trim().is_empty()
                    && token_resp.expires_at > chrono::Utc::now().timestamp(),
                "Copilot returned an empty or expired API token"
            );

            return Ok(CopilotApiToken {
                token: token_resp.token,
                expires_at: token_resp.expires_at,
            });
        }

        let retryable = token_exchange_retryable_status(status.as_u16());
        if retryable && attempt < TOKEN_EXCHANGE_MAX_ATTEMPTS {
            let delay_ms = token_exchange_backoff_ms(attempt);
            crate::logging::warn(&format!(
                "Copilot token exchange got transient HTTP {}, retrying in {}ms (attempt {}/{})",
                status, delay_ms, attempt, TOKEN_EXCHANGE_MAX_ATTEMPTS
            ));
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            continue;
        }

        let body = crate::util::http_error_body(resp, "HTTP error").await;
        if retryable {
            anyhow::bail!(
                "Copilot token exchange failed after {} attempts (HTTP {}): {}",
                attempt,
                status,
                body
            );
        }
        anyhow::bail!("Copilot token exchange failed (HTTP {}): {}", status, body);
    }
}

/// Run a live Copilot auth check and persist the result as a validation record.
///
/// This is the only definitive way to know a discovered GitHub token is actually
/// usable for Copilot: a token can exist locally while the account is banned,
/// not entitled, or otherwise rejected by the Copilot token service. We exchange
/// the GitHub OAuth token for a Copilot bearer token (the same call the live
/// provider makes) and record success/failure so presence-based readiness
/// surfaces (`validation_failure_blocks_auto_use`, `check_fast`) reflect reality.
///
/// Returns `Ok(())` when the token exchange succeeds, or the underlying error
/// (whose message embeds the HTTP status, e.g. `HTTP 401`/`HTTP 403`) otherwise.
pub async fn verify_copilot_credentials_live(client: &reqwest::Client) -> Result<()> {
    let endpoints = CopilotEndpoints::load()?;
    let github_token = load_github_token_with_endpoints(&endpoints)?;
    let result = exchange_github_token_with_endpoints(client, &github_token, &endpoints).await;

    let summary = match &result {
        Ok(_) => "copilot token exchange ok".to_string(),
        Err(err) => format!("{err}"),
    };
    let record = crate::auth::validation::ProviderValidationRecord {
        checked_at_ms: chrono::Utc::now().timestamp_millis(),
        success: result.is_ok(),
        provider_smoke_ok: Some(result.is_ok()),
        tool_smoke_ok: None,
        summary,
    };
    // Best-effort: a failure to persist must not change the live result.
    if let Err(error) = crate::auth::validation::save_for_key(&endpoints.validation_key(), record) {
        crate::logging::debug(&format!("Could not save Copilot validation: {error}"));
    }
    // Refresh the auth snapshot so readiness surfaces pick up the new record.
    crate::auth::AuthStatus::invalidate_cache();

    result.map(|_| ())
}

/// Convenience wrapper around [`verify_copilot_credentials_live`] that builds a
/// short-lived HTTP client. Useful for callers (e.g. the TUI crate) that do not
/// depend on `reqwest` directly.
pub async fn verify_copilot_credentials_live_default() -> Result<()> {
    let client = reqwest::Client::new();
    verify_copilot_credentials_live(&client).await
}

/// Initiate GitHub OAuth device flow for Copilot authentication.
/// Returns the device code response with user instructions.
pub async fn initiate_device_flow(client: &reqwest::Client) -> Result<DeviceCodeResponse> {
    initiate_device_flow_with_endpoints(client, &CopilotEndpoints::load()?).await
}

pub async fn initiate_device_flow_with_endpoints(
    client: &reqwest::Client,
    endpoints: &CopilotEndpoints,
) -> Result<DeviceCodeResponse> {
    let resp = client
        .post(&endpoints.device_code_url)
        .header("Accept", "application/json")
        .form(&[
            ("client_id", GITHUB_COPILOT_CLIENT_ID),
            ("scope", "read:user"),
        ])
        .send()
        .await
        .context("Failed to initiate GitHub device flow")?;

    if !resp.status().is_success() {
        let body = crate::util::http_error_body(resp, "HTTP error").await;
        anyhow::bail!("GitHub device flow failed: {}", body);
    }

    let mut challenge = resp
        .json::<DeviceCodeResponse>()
        .await
        .context("Failed to parse device code response")?;
    let verification = reqwest::Url::parse(&challenge.verification_uri)?;
    anyhow::ensure!(
        verification.scheme() == "https"
            && verification.host_str() == Some(endpoints.host.as_str())
            && verification.username().is_empty()
            && verification.password().is_none()
            && verification.port().is_none()
            && !challenge.device_code.is_empty()
            && !challenge.user_code.is_empty()
            && challenge.expires_in > 0,
        "Invalid GitHub device challenge for {}",
        endpoints.host
    );
    // Bound untrusted durations to the same 30-minute pending-flow lifetime.
    challenge.expires_in = challenge.expires_in.min(30 * 60);
    challenge.interval = challenge.interval.clamp(1, challenge.expires_in);
    Ok(challenge)
}

/// Poll for the access token after user has authorized the device.
/// Returns the GitHub OAuth token (gho_xxx format).
pub async fn poll_for_access_token(
    client: &reqwest::Client,
    device_code: &str,
    interval: u64,
) -> Result<String> {
    poll_for_access_token_with_endpoints(client, device_code, interval, &CopilotEndpoints::load()?)
        .await
}

pub async fn poll_for_access_token_with_endpoints(
    client: &reqwest::Client,
    device_code: &str,
    interval: u64,
    endpoints: &CopilotEndpoints,
) -> Result<String> {
    let mut interval = interval.clamp(1, 30 * 60);
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(interval)).await;

        let resp = client
            .post(&endpoints.access_token_url)
            .header("Accept", "application/json")
            .form(&[
                ("client_id", GITHUB_COPILOT_CLIENT_ID),
                ("device_code", device_code),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ])
            .send()
            .await
            .context("Failed to poll for access token")?;

        let status = resp.status();
        let token_resp: AccessTokenResponse = resp
            .json()
            .await
            .context("Failed to parse access token response")?;

        if let Some(token) = token_resp.access_token {
            anyhow::ensure!(
                status.is_success() && !token.trim().is_empty(),
                "Invalid GitHub access token response (HTTP {status})"
            );
            return Ok(token);
        }

        match token_resp.error.as_deref() {
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                interval = interval.saturating_add(5);
                continue;
            }
            Some("expired_token") => {
                anyhow::bail!("Device code expired. Please try again.");
            }
            Some("access_denied") => {
                anyhow::bail!("Authorization was denied by the user.");
            }
            Some(err) => {
                let desc = token_resp.error_description.as_deref().unwrap_or("");
                anyhow::bail!("GitHub auth error: {} - {}", err, desc);
            }
            None => {
                anyhow::bail!("Unexpected response from GitHub");
            }
        }
    }
}

/// Fetch available models from the Copilot API.
pub async fn fetch_available_models(
    client: &reqwest::Client,
    bearer_token: &str,
) -> Result<Vec<CopilotModelInfo>> {
    fetch_available_models_with_endpoints(client, bearer_token, &CopilotEndpoints::load()?).await
}

pub async fn fetch_available_models_with_endpoints(
    client: &reqwest::Client,
    bearer_token: &str,
    endpoints: &CopilotEndpoints,
) -> Result<Vec<CopilotModelInfo>> {
    let resp = client
        .get(format!("{}/models", endpoints.api_base))
        .header("Authorization", format!("Bearer {}", bearer_token))
        .header("Editor-Version", EDITOR_VERSION)
        .header("Editor-Plugin-Version", EDITOR_PLUGIN_VERSION)
        .header("Copilot-Integration-Id", COPILOT_INTEGRATION_ID)
        .send()
        .await
        .context("Failed to fetch Copilot models")?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = crate::util::http_error_body(resp, "HTTP error").await;
        anyhow::bail!("Copilot models fetch failed (HTTP {}): {}", status, body);
    }

    let models_resp: ModelsResponse = resp
        .json()
        .await
        .context("Failed to parse Copilot models response")?;

    anyhow::ensure!(
        !models_resp.data.is_empty()
            && models_resp
                .data
                .iter()
                .all(|model| !model.id.trim().is_empty()),
        "Copilot returned an empty or malformed model catalog"
    );
    Ok(models_resp.data)
}

/// Fetch the authenticated GitHub username using an OAuth token.
pub async fn fetch_github_username(client: &reqwest::Client, token: &str) -> Result<String> {
    fetch_github_username_with_endpoints(client, token, &CopilotEndpoints::load()?).await
}

pub async fn fetch_github_username_with_endpoints(
    client: &reqwest::Client,
    token: &str,
    endpoints: &CopilotEndpoints,
) -> Result<String> {
    let resp = client
        .get(format!("{}/user", endpoints.github_api_base))
        .header("Authorization", format!("Bearer {}", token))
        .header("User-Agent", EDITOR_VERSION)
        .send()
        .await
        .context("Failed to fetch GitHub user")?;

    if !resp.status().is_success() {
        anyhow::bail!("Failed to fetch GitHub user (HTTP {})", resp.status());
    }

    #[derive(Deserialize)]
    struct GithubUser {
        login: String,
    }

    let user: GithubUser = resp.json().await.context("Failed to parse GitHub user")?;
    Ok(user.login)
}
