/// Resolve the official Antigravity CLI without inspecting OAuth credentials.
/// An explicit override is authoritative, including when it is invalid.
pub fn official_cli_path() -> Option<std::path::PathBuf> {
    if let Some(path) = jcode_env::var_os("JCODE_ANTIGRAVITY_CLI") {
        let path = std::path::PathBuf::from(path);
        return executable_file(&path).then_some(path);
    }
    jcode_env::var_os("PATH").and_then(|paths| {
        let candidates = super::commands::command_candidates("agy");
        std::env::split_paths(&paths)
            .flat_map(|dir| candidates.iter().map(move |name| dir.join(name)))
            .find(|path| executable_file(path))
    })
}

fn executable_file(path: &std::path::Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn connected_marker_path() -> Option<std::path::PathBuf> {
    crate::storage::jcode_dir()
        .ok()
        .map(|dir| dir.join("antigravity_official_cli_connected"))
}

/// The CLI counts as available only once the user connected Antigravity to
/// jcode: an explicit CLI override, a completed `jcode login --provider
/// antigravity`, or previously saved tokens. Merely having `agy` on the PATH
/// must not make jcode start it (and sign in with the user's Google account).
pub fn official_cli_available() -> bool {
    if official_cli_path().is_none() {
        return false;
    }
    jcode_env::var_os("JCODE_ANTIGRAVITY_CLI").is_some()
        || connected_marker_path().is_some_and(|path| path.exists())
        || tokens_path().is_ok_and(|path| path.exists())
}

/// Let the official CLI own its interactive authentication and token storage.
pub async fn login_official_cli(no_browser: bool) -> anyhow::Result<()> {
    anyhow::ensure!(
        !no_browser,
        "Antigravity ACP does not support jcode --no-browser. Run `agy acp --login` directly using the official CLI's supported login options."
    );
    let executable = official_cli_path().ok_or_else(|| anyhow::anyhow!("Official Antigravity CLI not found. Install `agy` or set JCODE_ANTIGRAVITY_CLI, then run `agy acp --login`."))?;
    let status = jcode_env::tokio_command(executable)
        .args(["acp", "--login"])
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .status()
        .await?;
    anyhow::ensure!(
        status.success(),
        "Official Antigravity login failed ({status}). Run `agy acp --login` directly for diagnostics."
    );
    record_official_cli_login();
    Ok(())
}

/// Records that the user connected Antigravity through jcode, after any
/// successful official `agy acp --login` (the CLI command or the TUI's
/// `/login antigravity`). Best effort: the login itself already succeeded, so
/// a failed marker write must not turn it into a login error.
pub fn record_official_cli_login() {
    if let Some(marker) = connected_marker_path() {
        let written = marker
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&marker, b"connected\n"));
        if let Err(error) = written {
            crate::logging::warn(&format!(
                "Failed to record Antigravity login at {}: {error}",
                marker.display()
            ));
        }
    }
}

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{self, IsTerminal, Write};

const GOOGLE_AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const GOOGLE_USERINFO_URL: &str = "https://www.googleapis.com/oauth2/v1/userinfo?alt=json";
pub const DEFAULT_PORT: u16 = 51121;
const LOOPBACK_HOST: &str = "127.0.0.1";
const REDIRECT_PATH: &str = "/oauth-callback";
// OAuth credentials from Google's Antigravity desktop app.
// These are for a desktop OAuth client where the client secret is safe to embed.
// Env vars remain available as optional overrides.
// gitleaks:allow - public desktop OAuth credentials, safe to embed
const ANTIGRAVITY_CLIENT_ID: &str =
    "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com"; // gitleaks:allow
const ANTIGRAVITY_CLIENT_SECRET: &str = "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"; // gitleaks:allow
const CLIENT_ID_ENV: &str = "JCODE_ANTIGRAVITY_CLIENT_ID";
const CLIENT_SECRET_ENV: &str = "JCODE_ANTIGRAVITY_CLIENT_SECRET";
const VERSION_ENV: &str = "JCODE_ANTIGRAVITY_VERSION";
const ANTIGRAVITY_VERSION: &str = "2.30.0";
// Google gates the Gemini 4 catalog (Neon, Argon, Hydrogen tiers) on the Hub
// client identity: `antigravity/<v>` gets the legacy free catalog and 404s on
// `gemini-4-neon-*`, while `antigravity/hub/<v>` gets the full paid catalog.
const ANTIGRAVITY_SCOPES: &[&str] = &[
    "https://www.googleapis.com/auth/cloud-platform",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/userinfo.profile",
    "https://www.googleapis.com/auth/cclog",
    "https://www.googleapis.com/auth/experimentsandconfigs",
];
const LOAD_ENDPOINTS: &[&str] = &[
    "https://daily-cloudcode-pa.googleapis.com",
    "https://cloudcode-pa.googleapis.com",
    "https://daily-cloudcode-pa.sandbox.googleapis.com",
    "https://autopush-cloudcode-pa.sandbox.googleapis.com",
];
const GOOGLE_OAUTH_USER_AGENT: &str = "google-api-nodejs-client/9.15.1";

fn antigravity_client_id() -> String {
    jcode_env::var(CLIENT_ID_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| ANTIGRAVITY_CLIENT_ID.to_string())
}

fn antigravity_client_secret() -> String {
    jcode_env::var(CLIENT_SECRET_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| ANTIGRAVITY_CLIENT_SECRET.to_string())
}

fn antigravity_version() -> String {
    jcode_env::var(VERSION_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| ANTIGRAVITY_VERSION.to_string())
}

fn metadata_platform() -> &'static str {
    // The Cloud Code backend currently rejects OS-specific string enum values
    // such as MACOS, WINDOWS, and LINUX for ClientMetadata.Platform. Use the
    // string value that is accepted across platforms instead of varying by OS.
    "PLATFORM_UNSPECIFIED"
}

fn user_agent() -> String {
    if cfg!(target_os = "windows") {
        format!("antigravity/hub/{} windows/amd64", antigravity_version())
    } else if cfg!(target_arch = "aarch64") {
        format!("antigravity/hub/{} darwin/arm64", antigravity_version())
    } else {
        format!("antigravity/hub/{} darwin/amd64", antigravity_version())
    }
}

fn client_metadata_header() -> String {
    format!(
        "{{\"ideType\":\"ANTIGRAVITY\",\"platform\":\"{}\",\"pluginType\":\"GEMINI\"}}",
        metadata_platform()
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AntigravityTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

impl AntigravityTokens {
    pub fn is_expired(&self) -> bool {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.expires_at <= now_ms + 60_000
    }
}

#[derive(Debug, Deserialize)]
struct GoogleTokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    expires_in: i64,
}

#[derive(Debug, Deserialize)]
struct GoogleUserInfo {
    email: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadCodeAssistResponse {
    #[serde(default)]
    cloudaicompanion_project: Option<serde_json::Value>,
}

pub fn tokens_path() -> Result<std::path::PathBuf> {
    Ok(crate::storage::jcode_dir()?.join("antigravity_oauth.json"))
}

pub fn load_tokens() -> Result<AntigravityTokens> {
    let path = tokens_path()?;
    if path.exists() {
        crate::storage::harden_secret_file_permissions(&path);
        return crate::storage::read_json(&path).map_err(|_| {
            anyhow::anyhow!(
                "No Antigravity tokens found. Run `jcode login --provider antigravity`."
            )
        });
    }

    if let Some(tokens) = crate::auth::external::load_antigravity_oauth_tokens() {
        return Ok(AntigravityTokens {
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            expires_at: tokens.expires_at,
            email: None,
            project_id: None,
        });
    }

    anyhow::bail!("No Antigravity tokens found. Run `jcode login --provider antigravity`.");
}

pub fn save_tokens(tokens: &AntigravityTokens) -> Result<()> {
    let path = tokens_path()?;
    crate::storage::write_json_secret(&path, tokens)
}

pub fn has_cached_auth() -> bool {
    load_tokens().is_ok()
}

pub async fn load_or_refresh_tokens() -> Result<AntigravityTokens> {
    let tokens = load_tokens()?;
    if tokens.is_expired() {
        refresh_tokens(&tokens).await
    } else {
        Ok(tokens)
    }
}

/// Refresh Antigravity OAuth tokens, serialized via the refresh coordinator
/// so concurrent callers do not race the token endpoint and the stored file.
pub async fn refresh_tokens(tokens: &AntigravityTokens) -> Result<AntigravityTokens> {
    crate::auth::refresh_coordinator::single_flight(
        "antigravity".to_string(),
        || load_tokens().ok(),
        |stored: &AntigravityTokens| !stored.is_expired(),
        {
            let observed = tokens.clone();
            move |stored: Option<AntigravityTokens>| async move {
                let source = stored.unwrap_or(observed);
                refresh_tokens_uncoordinated(&source).await
            }
        },
    )
    .await
}

async fn refresh_tokens_uncoordinated(tokens: &AntigravityTokens) -> Result<AntigravityTokens> {
    let result: Result<AntigravityTokens> = async {
        let token = crate::auth::google_oauth::refresh_access_token(
            "Antigravity",
            &antigravity_client_id(),
            &antigravity_client_secret(),
            &tokens.refresh_token,
            Some(GOOGLE_OAUTH_USER_AGENT),
        )
        .await?;

        let mut refreshed = AntigravityTokens {
            access_token: token.access_token,
            refresh_token: token.refresh_token,
            expires_at: token.expires_at_ms,
            email: tokens.email.clone(),
            project_id: tokens.project_id.clone(),
        };

        if refreshed.email.is_none() {
            refreshed.email = fetch_email(&refreshed.access_token).await.ok();
        }
        if refreshed.project_id.is_none() {
            refreshed.project_id = fetch_project_id(&refreshed.access_token).await.ok();
        }

        save_tokens(&refreshed)?;
        Ok(refreshed)
    }
    .await;

    // Shared recorder: a permanently rejected refresh token becomes terminal
    // so background sweeps stop retrying it; transient failures stay retryable.
    crate::auth::refresh_state::record_refresh_outcome(
        "antigravity",
        &tokens.refresh_token,
        &result,
    );

    result
}

pub async fn login(no_browser: bool) -> Result<AntigravityTokens> {
    let (verifier, challenge) = crate::auth::oauth::generate_pkce_public();
    let state = crate::auth::oauth::generate_state_public();
    let redirect_uri = redirect_uri(DEFAULT_PORT);
    let auth_url = build_auth_url(&redirect_uri, &challenge, &state)?;

    if !crate::auth::browser_suppressed(no_browser)
        && let Ok(listener) = crate::auth::oauth::bind_callback_listener(DEFAULT_PORT)
    {
        eprintln!("\nOpening browser for Antigravity login...\n");
        eprintln!("If the browser didn't open, visit:\n{}\n", auth_url);
        if let Some(qr) = crate::auth::login_ui::qr_section(
            &auth_url,
            "Scan this QR on another device if this machine has no browser:",
            "    ",
            crate::auth::browser_suppressed(no_browser),
        ) {
            eprintln!("{qr}\n");
        }

        let browser_opened = crate::companion_client::open_url(&auth_url);
        if browser_opened {
            eprintln!(
                "Waiting up to 300s for automatic callback on {}",
                redirect_uri
            );
            eprintln!(
                "If the browser lands on a loopback error page instead of returning to jcode, copy the full URL from the address bar and re-run with `--no-browser` to paste it manually."
            );
            match tokio::time::timeout(
                std::time::Duration::from_secs(300),
                crate::auth::oauth::wait_for_callback_async_on_listener(listener, &state),
            )
            .await
            {
                Ok(Ok(code)) => {
                    return exchange_callback_code(&code, &verifier, &redirect_uri).await;
                }
                Ok(Err(err)) => {
                    eprintln!(
                        "Automatic callback failed ({err}). Falling back to manual callback paste."
                    );
                }
                Err(_) => {
                    eprintln!(
                        "Timed out waiting for callback. Falling back to manual callback paste."
                    );
                }
            }
        } else {
            eprintln!(
                "Couldn't open a browser on this machine. Falling back to manual callback paste.\n"
            );
        }
    }

    manual_login(&verifier, &state, &redirect_uri, &auth_url, no_browser).await
}

async fn manual_login(
    verifier: &str,
    expected_state: &str,
    redirect_uri: &str,
    auth_url: &str,
    no_browser: bool,
) -> Result<AntigravityTokens> {
    if !io::stdin().is_terminal() {
        anyhow::bail!(
            "Antigravity login needs an interactive terminal for manual callback entry. Re-run in an interactive terminal."
        );
    }

    eprintln!("\nManual Antigravity auth required.\n");
    eprintln!("Open this URL in your browser:\n\n{}\n", auth_url);
    if let Some(qr) = crate::auth::login_ui::qr_section(
        auth_url,
        "Scan this QR on another device if needed:",
        "    ",
        crate::auth::browser_suppressed(no_browser),
    ) {
        eprintln!("{qr}\n");
    }
    if !crate::auth::browser_suppressed(no_browser) {
        let _ = crate::companion_client::open_url(auth_url);
    }
    eprintln!(
        "After approving access, paste the full callback URL (or query string) here so jcode can verify the login state.\n"
    );
    eprintln!(
        "If the browser shows a local callback error, copy the full URL from the address bar before closing the tab.\n"
    );
    eprint!("Callback URL: ");
    io::stdout().flush()?;
    let input = crate::auth::login_ui::read_secret_line()?;
    if input.trim().is_empty() {
        anyhow::bail!("No callback URL provided.");
    }

    exchange_callback_input(verifier, &input, Some(expected_state), redirect_uri).await
}

pub async fn exchange_callback_input(
    verifier: &str,
    input: &str,
    expected_state: Option<&str>,
    redirect_uri: &str,
) -> Result<AntigravityTokens> {
    let code = if let Some(expected_state) = expected_state {
        let (code, callback_state) = crate::auth::oauth::parse_callback_input_with_state(input)?;
        if callback_state != expected_state {
            anyhow::bail!(
                "OAuth state mismatch. Start Antigravity login again and use the latest callback URL."
            );
        }
        code
    } else {
        input.trim().to_string()
    };

    let tokens = exchange_authorization_code(&code, verifier, redirect_uri).await?;
    save_tokens(&tokens)?;
    Ok(tokens)
}

pub async fn exchange_callback_code(
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<AntigravityTokens> {
    let tokens = exchange_authorization_code(code, verifier, redirect_uri).await?;
    save_tokens(&tokens)?;
    Ok(tokens)
}

async fn exchange_authorization_code(
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<AntigravityTokens> {
    let client = crate::provider::shared_http_client();
    let client_id = antigravity_client_id();
    let client_secret = antigravity_client_secret();
    let resp = client
        .post(GOOGLE_TOKEN_URL)
        .header(reqwest::header::USER_AGENT, GOOGLE_OAUTH_USER_AGENT)
        .form(&vec![
            ("grant_type", "authorization_code".to_string()),
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("code", code.trim().to_string()),
            ("code_verifier", verifier.to_string()),
            ("redirect_uri", redirect_uri.to_string()),
        ])
        .send()
        .await
        .context("Failed to exchange Antigravity authorization code")?;

    if !resp.status().is_success() {
        let body = crate::util::http_error_body(resp, "HTTP error").await;
        anyhow::bail!("Antigravity token exchange failed: {}", body.trim());
    }

    let token_resp: GoogleTokenResponse = resp
        .json()
        .await
        .context("Failed to parse Antigravity token exchange response")?;

    let refresh_token = token_resp.refresh_token.ok_or_else(|| {
        anyhow::anyhow!(
            "No refresh token received. Revoke access at https://myaccount.google.com/permissions and try again."
        )
    })?;

    let email = fetch_email(&token_resp.access_token).await.ok();
    let project_id = fetch_project_id(&token_resp.access_token).await.ok();

    Ok(AntigravityTokens {
        access_token: token_resp.access_token,
        refresh_token,
        expires_at: chrono::Utc::now().timestamp_millis() + (token_resp.expires_in * 1000),
        email,
        project_id,
    })
}

pub async fn fetch_email(access_token: &str) -> Result<String> {
    let client = crate::provider::shared_http_client();
    let resp = client
        .get(GOOGLE_USERINFO_URL)
        .header(reqwest::header::USER_AGENT, GOOGLE_OAUTH_USER_AGENT)
        .bearer_auth(access_token)
        .send()
        .await
        .context("Failed to fetch Antigravity Google profile")?;

    if !resp.status().is_success() {
        let body = crate::util::http_error_body(resp, "HTTP error").await;
        anyhow::bail!(
            "Failed to fetch Antigravity Google profile: {}",
            body.trim()
        );
    }

    let profile: GoogleUserInfo = resp
        .json()
        .await
        .context("Failed to parse Antigravity Google profile")?;
    profile
        .email
        .filter(|email| !email.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("Google profile did not include an email address"))
}

/// Ordered list of `loadCodeAssist` hosts to probe for project resolution:
/// the currently configured/default Cloud Code endpoint first, then the
/// fixed fallback list (deduplicated).
///
/// Kept as a pure helper so the ordering is unit-testable without a network
/// call. See [`fetch_project_id`] for why the configured endpoint must be
/// tried first.
fn project_lookup_endpoints(configured_endpoint: &str) -> Vec<String> {
    std::iter::once(configured_endpoint.to_string())
        .chain(
            LOAD_ENDPOINTS
                .iter()
                .filter(|endpoint| **endpoint != configured_endpoint)
                .map(|endpoint| endpoint.to_string()),
        )
        .collect()
}

pub async fn fetch_project_id(access_token: &str) -> Result<String> {
    // Try the configured endpoint (`JCODE_ANTIGRAVITY_ENDPOINT`, defaulting to
    // the daily Cloud Code host) before the fixed fallback list. Without this,
    // an account whose project can only be resolved through an explicitly
    // configured endpoint would have its project lookup probe only the
    // hardcoded hosts below, never the one actually configured for inference.
    let configured_endpoint = jcode_provider_antigravity::antigravity_endpoint();
    let candidate_endpoints = project_lookup_endpoints(&configured_endpoint);
    fetch_project_id_from_endpoints(access_token, &candidate_endpoints).await
}

#[derive(Serialize)]
struct ProjectLookupRequest<'a> {
    metadata: ProjectLookupMetadata<'a>,
}

// Field order matches the legacy serde_json map's serialized key order.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectLookupMetadata<'a> {
    ide_type: &'a str,
    platform: &'a str,
    plugin_type: &'a str,
}

fn project_lookup_request(platform: &str) -> ProjectLookupRequest<'_> {
    ProjectLookupRequest {
        metadata: ProjectLookupMetadata {
            ide_type: "ANTIGRAVITY",
            platform,
            plugin_type: "GEMINI",
        },
    }
}

/// Core of [`fetch_project_id`], taking an explicit ordered endpoint list so
/// it is unit-testable against local mock servers instead of only the
/// production Cloud Code hosts.
///
/// Every failure mode (transport error, non-2xx status, a 2xx response that
/// isn't valid `loadCodeAssist` JSON, or a response missing a project id) is
/// recorded and the loop moves on to the next candidate endpoint rather than
/// returning early: an account whose project is only resolvable through a
/// later endpoint in the list must not be blocked by an earlier endpoint's
/// unexpected response shape.
async fn fetch_project_id_from_endpoints(
    access_token: &str,
    candidate_endpoints: &[String],
) -> Result<String> {
    let client = crate::provider::shared_http_client();
    let headers = antigravity_headers(access_token)?;
    let body = project_lookup_request(metadata_platform());
    let mut errors = Vec::new();

    for base_url in candidate_endpoints {
        let resp = match client
            .post(format!("{base_url}/v1internal:loadCodeAssist"))
            .headers(headers.clone())
            .json(&body)
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                errors.push(format!("{base_url}: {err}"));
                continue;
            }
        };

        if !resp.status().is_success() {
            let status = resp.status();
            let text = crate::util::http_error_body(resp, "HTTP error").await;
            errors.push(format!("{base_url}: HTTP {status} {}", text.trim()));
            continue;
        }

        let parsed: LoadCodeAssistResponse = match resp.json().await {
            Ok(parsed) => parsed,
            Err(err) => {
                errors.push(format!(
                    "{base_url}: failed to parse loadCodeAssist response: {err}"
                ));
                continue;
            }
        };
        if let Some(project_id) = extract_project_id(parsed.cloudaicompanion_project) {
            return Ok(project_id);
        }
        errors.push(format!("{base_url}: project id missing from response"));
    }

    anyhow::bail!(
        "Failed to resolve Antigravity project via loadCodeAssist: {}",
        errors.join("; ")
    )
}

pub fn build_auth_url(redirect_uri: &str, challenge: &str, state: &str) -> Result<String> {
    let scope = ANTIGRAVITY_SCOPES.join(" ");
    let client_id = antigravity_client_id();
    Ok(format!(
        "{base}?response_type=code&client_id={client_id}&redirect_uri={redirect_uri}&scope={scope}&code_challenge={challenge}&code_challenge_method=S256&state={state}&access_type=offline&prompt=consent",
        base = GOOGLE_AUTHORIZE_URL,
        client_id = urlencoding::encode(&client_id),
        redirect_uri = urlencoding::encode(redirect_uri),
        scope = urlencoding::encode(&scope),
        challenge = urlencoding::encode(challenge),
        state = urlencoding::encode(state),
    ))
}

pub fn redirect_uri(port: u16) -> String {
    format!("http://{LOOPBACK_HOST}:{port}{REDIRECT_PATH}")
}

fn antigravity_headers(access_token: &str) -> Result<reqwest::header::HeaderMap> {
    use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, USER_AGENT};

    let mut headers = HeaderMap::new();
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {access_token}"))
            .context("invalid Antigravity authorization header")?,
    );
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(
        USER_AGENT,
        HeaderValue::from_str(&user_agent()).context("invalid Antigravity user-agent header")?,
    );
    headers.insert(
        reqwest::header::HeaderName::from_static("x-goog-api-client"),
        HeaderValue::from_static("google-cloud-sdk vscode_cloudshelleditor/0.1"),
    );
    headers.insert(
        reqwest::header::HeaderName::from_static("client-metadata"),
        HeaderValue::from_str(&client_metadata_header())
            .context("invalid Antigravity client-metadata header")?,
    );
    Ok(headers)
}

fn extract_project_id(value: Option<serde_json::Value>) -> Option<String> {
    match value {
        Some(serde_json::Value::String(project_id)) => {
            let trimmed = project_id.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Some(serde_json::Value::Object(map)) => map
            .get("id")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::lock_test_env;

    #[test]
    fn official_cli_override_is_authoritative_and_ignores_tokens() {
        let _guard = lock_test_env();
        let previous = jcode_env::var_os("JCODE_ANTIGRAVITY_CLI");
        let dir = tempfile::tempdir().unwrap();
        crate::env::set_var("JCODE_ANTIGRAVITY_CLI", dir.path().join("missing-agy"));
        assert!(!official_cli_available());
        crate::env::set_var("JCODE_ANTIGRAVITY_CLI", std::env::current_exe().unwrap());
        assert!(official_cli_available());
        crate::env::set_var("JCODE_ANTIGRAVITY_CLI", dir.path());
        assert!(!official_cli_available(), "a directory is not a CLI");
        match previous {
            Some(value) => crate::env::set_var("JCODE_ANTIGRAVITY_CLI", value),
            None => crate::env::remove_var("JCODE_ANTIGRAVITY_CLI"),
        }
    }

    struct EnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);

    impl EnvRestore {
        fn capture(keys: &[&'static str]) -> Self {
            Self(keys.iter().map(|k| (*k, jcode_env::var_os(k))).collect())
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            for (key, value) in self.0.drain(..) {
                match value {
                    Some(value) => crate::env::set_var(key, value),
                    None => crate::env::remove_var(key),
                }
            }
        }
    }

    #[cfg(unix)]
    fn fake_agy_on_path(dir: &std::path::Path) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let cli = bin.join("agy");
        std::fs::write(&cli, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        crate::env::set_var("PATH", &bin);
        cli
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agy_on_path_is_unavailable_until_connected_through_jcode() {
        let _guard = lock_test_env();
        let dir = tempfile::tempdir().unwrap();
        let _restore = EnvRestore::capture(&["JCODE_ANTIGRAVITY_CLI", "JCODE_HOME", "PATH"]);
        crate::env::remove_var("JCODE_ANTIGRAVITY_CLI");
        crate::env::set_var("JCODE_HOME", dir.path().join("home"));
        fake_agy_on_path(dir.path());

        assert!(
            !official_cli_available(),
            "agy on PATH alone must not count as connected"
        );
        login_official_cli(false).await.unwrap();
        assert!(official_cli_available());
    }

    #[cfg(unix)]
    #[test]
    fn recorded_tui_login_makes_agy_available() {
        let _guard = lock_test_env();
        let dir = tempfile::tempdir().unwrap();
        let _restore = EnvRestore::capture(&["JCODE_ANTIGRAVITY_CLI", "JCODE_HOME", "PATH"]);
        crate::env::remove_var("JCODE_ANTIGRAVITY_CLI");
        crate::env::set_var("JCODE_HOME", dir.path().join("home"));
        fake_agy_on_path(dir.path());

        assert!(!official_cli_available());
        record_official_cli_login();
        assert!(official_cli_available());
    }

    #[cfg(unix)]
    #[test]
    fn connection_signals_other_than_login_marker_enable_agy() {
        let _guard = lock_test_env();
        let dir = tempfile::tempdir().unwrap();
        let _restore = EnvRestore::capture(&["JCODE_ANTIGRAVITY_CLI", "JCODE_HOME", "PATH"]);
        crate::env::remove_var("JCODE_ANTIGRAVITY_CLI");
        crate::env::set_var("JCODE_HOME", dir.path().join("home"));
        let cli = fake_agy_on_path(dir.path());
        assert!(!official_cli_available());

        let tokens = tokens_path().unwrap();
        std::fs::create_dir_all(tokens.parent().unwrap()).unwrap();
        std::fs::write(&tokens, "{}").unwrap();
        assert!(official_cli_available(), "saved tokens count as connected");
        std::fs::remove_file(&tokens).unwrap();
        assert!(!official_cli_available());

        crate::env::set_var("JCODE_ANTIGRAVITY_CLI", &cli);
        assert!(official_cli_available(), "explicit override counts");
    }

    #[cfg(unix)]
    #[test]
    fn connected_without_agy_is_unavailable() {
        let _guard = lock_test_env();
        let dir = tempfile::tempdir().unwrap();
        let _restore = EnvRestore::capture(&["JCODE_ANTIGRAVITY_CLI", "JCODE_HOME", "PATH"]);
        crate::env::remove_var("JCODE_ANTIGRAVITY_CLI");
        crate::env::set_var("JCODE_HOME", dir.path().join("home"));
        crate::env::set_var("PATH", dir.path().join("empty"));
        let tokens = tokens_path().unwrap();
        std::fs::create_dir_all(tokens.parent().unwrap()).unwrap();
        std::fs::write(&tokens, "{}").unwrap();
        assert!(!official_cli_available());
    }

    #[tokio::test]
    async fn official_login_rejects_no_browser_before_launching() {
        let error = login_official_cli(true).await.unwrap_err().to_string();
        assert!(error.contains("--no-browser"));
        assert!(error.contains("agy acp --login"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn official_login_invokes_acp_login_and_preserves_legacy_tokens() {
        use std::os::unix::fs::PermissionsExt;
        let _guard = lock_test_env();
        let dir = tempfile::tempdir().unwrap();
        let previous_cli = jcode_env::var_os("JCODE_ANTIGRAVITY_CLI");
        let previous_home = jcode_env::var_os("JCODE_HOME");
        crate::env::set_var("JCODE_HOME", dir.path());
        let legacy = tokens_path().unwrap();
        std::fs::write(&legacy, "legacy credentials remain untouched").unwrap();
        let cli = dir.path().join("agy");
        std::fs::write(
            &cli,
            "#!/bin/sh\n[ \"$#\" = 2 ] && [ \"$1\" = acp ] && [ \"$2\" = --login ]\n",
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        crate::env::set_var("JCODE_ANTIGRAVITY_CLI", &cli);
        login_official_cli(false).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&legacy).unwrap(),
            "legacy credentials remain untouched"
        );
        std::fs::write(&cli, "#!/bin/sh\nexit 7\n").unwrap();
        assert!(
            login_official_cli(false)
                .await
                .unwrap_err()
                .to_string()
                .contains("failed")
        );
        match previous_cli {
            Some(value) => crate::env::set_var("JCODE_ANTIGRAVITY_CLI", value),
            None => crate::env::remove_var("JCODE_ANTIGRAVITY_CLI"),
        }
        match previous_home {
            Some(value) => crate::env::set_var("JCODE_HOME", value),
            None => crate::env::remove_var("JCODE_HOME"),
        }
    }

    #[test]
    fn build_auth_url_includes_antigravity_scope_and_redirect() {
        let _guard = lock_test_env();
        crate::env::set_var(
            CLIENT_ID_ENV,
            "test-antigravity-client-id.apps.googleusercontent.com",
        );
        let url = build_auth_url(
            "http://127.0.0.1:51121/oauth-callback",
            "challenge",
            "state",
        )
        .expect("build auth url");
        assert!(url.contains("client_id=test-antigravity-client-id.apps.googleusercontent.com"));
        assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A51121%2Foauth-callback"));
        assert!(url.contains("code_challenge=challenge"));
        assert!(url.contains("state=state"));
        assert!(url.contains("cloud-platform"));
        assert!(url.contains("experimentsandconfigs"));
        crate::env::remove_var(CLIENT_ID_ENV);
    }

    #[test]
    fn build_auth_url_uses_default_client_id_when_env_missing() {
        let _guard = lock_test_env();
        crate::env::remove_var(CLIENT_ID_ENV);
        let url = build_auth_url(
            "http://127.0.0.1:51121/oauth-callback",
            "challenge",
            "state",
        )
        .expect("missing env should use built-in client id");
        assert!(url.contains(&format!(
            "client_id={}",
            urlencoding::encode(ANTIGRAVITY_CLIENT_ID)
        )));
    }

    #[test]
    fn blank_env_vars_fall_back_to_built_in_credentials() {
        let _guard = lock_test_env();
        crate::env::set_var(CLIENT_ID_ENV, "   ");
        crate::env::set_var(CLIENT_SECRET_ENV, "   ");

        assert_eq!(antigravity_client_id(), ANTIGRAVITY_CLIENT_ID);
        assert_eq!(antigravity_client_secret(), ANTIGRAVITY_CLIENT_SECRET);

        crate::env::remove_var(CLIENT_ID_ENV);
        crate::env::remove_var(CLIENT_SECRET_ENV);
    }

    #[test]
    fn redirect_uri_uses_ipv4_loopback() {
        assert_eq!(
            redirect_uri(DEFAULT_PORT),
            "http://127.0.0.1:51121/oauth-callback"
        );
    }

    #[test]
    fn client_metadata_uses_backend_accepted_platform() {
        assert_eq!(metadata_platform(), "PLATFORM_UNSPECIFIED");
        assert!(client_metadata_header().contains("\"platform\":\"PLATFORM_UNSPECIFIED\""));
    }

    #[test]
    fn project_lookup_request_matches_legacy_bytes_and_builder_owns_body() {
        let legacy = serde_json::json!({
            "metadata": {
                "ideType": "ANTIGRAVITY",
                "platform": metadata_platform(),
                "pluginType": "GEMINI"
            }
        });
        let expected = serde_json::to_vec(&legacy).expect("serialize legacy metadata");
        assert_eq!(
            expected,
            br#"{"metadata":{"ideType":"ANTIGRAVITY","platform":"PLATFORM_UNSPECIFIED","pluginType":"GEMINI"}}"#
        );
        let client = reqwest::Client::new();
        let builder = {
            let platform = metadata_platform().to_owned();
            let body = project_lookup_request(&platform);
            assert!(std::ptr::eq(body.metadata.platform, platform.as_str()));
            assert_eq!(serde_json::to_vec(&body).unwrap(), expected);
            client
                .post("http://localhost/v1internal:loadCodeAssist")
                .json(&body)
        };
        let request = builder.build().expect("build request after metadata drops");
        assert_eq!(
            request.body().and_then(reqwest::Body::as_bytes),
            Some(expected.as_slice())
        );
    }

    #[test]
    fn project_lookup_tries_configured_endpoint_first() {
        let endpoints = project_lookup_endpoints("https://configured.example.com");
        assert_eq!(endpoints[0], "https://configured.example.com");
        // The fixed fallback list still follows, unchanged and deduplicated.
        assert_eq!(endpoints.len(), 1 + LOAD_ENDPOINTS.len());
        for fallback in LOAD_ENDPOINTS {
            assert!(endpoints.contains(&fallback.to_string()));
        }
    }

    #[test]
    fn project_lookup_deduplicates_when_configured_endpoint_is_already_a_fallback() {
        let configured = LOAD_ENDPOINTS[0];
        let endpoints = project_lookup_endpoints(configured);
        assert_eq!(endpoints[0], configured);
        assert_eq!(endpoints.len(), LOAD_ENDPOINTS.len());
        assert_eq!(
            endpoints
                .iter()
                .filter(|endpoint| *endpoint == configured)
                .count(),
            1
        );
    }

    /// Bind a one-shot local HTTP server that replies to every connection
    /// with `body` (a full raw HTTP response, status line included), and
    /// return its `http://127.0.0.1:<port>` base URL. Used to exercise
    /// [`fetch_project_id_from_endpoints`]'s fallback behavior against
    /// specific malformed/unexpected responses without touching the real
    /// Cloud Code hosts.
    async fn spawn_one_shot_http_server(body: &'static str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local test server");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = [0u8; 4096];
                // Drain the request so the client isn't left waiting on a
                // half-closed connection before we reply.
                let _ = stream.read(&mut buf).await;
                let _ = stream.write_all(body.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn fetch_project_id_falls_back_past_a_response_that_is_not_valid_json() {
        // First candidate: HTTP 200 but a body that isn't valid
        // `loadCodeAssist` JSON (e.g. an HTML error page from a
        // misconfigured endpoint). This must not abort the whole lookup;
        // it must be recorded as an error and the loop must continue to
        // the next candidate, which resolves the project normally.
        let bad_json_endpoint = spawn_one_shot_http_server(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 13\r\nConnection: close\r\n\r\n<html>oops</html>",
        )
        .await;
        let good_endpoint = spawn_one_shot_http_server(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"cloudaicompanionProject\":\"proj-from-fallback\"}",
        )
        .await;

        let project = fetch_project_id_from_endpoints(
            "test-access-token",
            &[bad_json_endpoint, good_endpoint],
        )
        .await
        .expect("fallback endpoint should resolve the project");

        assert_eq!(project, "proj-from-fallback");
    }

    #[tokio::test]
    async fn fetch_project_id_fails_with_all_errors_when_every_endpoint_is_bad() {
        let bad_json_endpoint = spawn_one_shot_http_server(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\nnot json",
        )
        .await;

        let err = fetch_project_id_from_endpoints("test-access-token", &[bad_json_endpoint])
            .await
            .expect_err("no endpoint returned a usable project id");
        let message = err.to_string();
        assert!(
            message.contains("failed to parse loadCodeAssist response"),
            "unexpected error message: {message}"
        );
    }

    #[test]
    fn extract_project_id_supports_string_or_object() {
        assert_eq!(
            extract_project_id(Some(serde_json::Value::String("proj-123".to_string()))),
            Some("proj-123".to_string())
        );
        assert_eq!(
            extract_project_id(Some(serde_json::json!({ "id": "proj-456" }))),
            Some("proj-456".to_string())
        );
        assert_eq!(
            extract_project_id(Some(serde_json::json!({ "id": "   " }))),
            None
        );
    }
}

/// A fresh Google id token for the stored Antigravity login, for proving its
/// email to the Jcode account service.
pub async fn fresh_id_token() -> Result<(Option<String>, String)> {
    let tokens = load_tokens()?;
    let refreshed = crate::auth::google_oauth::refresh_access_token(
        "Antigravity",
        &antigravity_client_id(),
        &antigravity_client_secret(),
        &tokens.refresh_token,
        Some(GOOGLE_OAUTH_USER_AGENT),
    )
    .await?;
    let id_token = refreshed
        .id_token
        .clone()
        .ok_or_else(|| anyhow::anyhow!("Antigravity refresh returned no id token"))?;
    save_tokens(&AntigravityTokens {
        access_token: refreshed.access_token,
        refresh_token: refreshed.refresh_token,
        expires_at: refreshed.expires_at_ms,
        email: tokens.email.clone(),
        project_id: tokens.project_id.clone(),
    })?;
    Ok((tokens.email, id_token))
}
