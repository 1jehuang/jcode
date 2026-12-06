use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{self, IsTerminal, Write};

const GOOGLE_AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const GOOGLE_USERINFO_URL: &str = "https://www.googleapis.com/oauth2/v2/userinfo";
pub const GEMINI_MANUAL_REDIRECT_URI: &str = "https://codeassist.google.com/authcode";
pub const GEMINI_CLI_AUTH_SOURCE_ID: &str = "gemini_cli_oauth_creds";
// OAuth credentials from Google's official Gemini CLI (@google/gemini-cli).
// These are for a "Desktop app" OAuth type where the client secret is safe to embed.
// See: https://developers.google.com/identity/protocols/oauth2#installed
// gitleaks:allow - public desktop OAuth credentials, safe to embed
const GEMINI_CLIENT_ID: &str =
    "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com"; // gitleaks:allow
const GEMINI_CLIENT_SECRET: &str = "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"; // gitleaks:allow
// Env vars can override the hardcoded credentials if needed
const GEMINI_CLIENT_ID_ENV: &str = "GEMINI_CLIENT_ID";
const GEMINI_CLIENT_SECRET_ENV: &str = "GEMINI_CLIENT_SECRET";
const GEMINI_SCOPES: &[&str] = &[
    "https://www.googleapis.com/auth/cloud-platform",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/userinfo.profile",
];

/// Environment variable names that hold an official Gemini Developer API key
/// (Google AI Studio). Checked in order; the first non-empty value wins.
pub const GEMINI_API_KEY_ENV_VARS: &[&str] = &["GEMINI_API_KEY", "GOOGLE_API_KEY"];
/// Config file that may persist a saved Gemini Developer API key.
pub const GEMINI_API_KEY_ENV_FILE: &str = "gemini.env";

/// Resolve an official Gemini Developer API key from the environment or the
/// saved `gemini.env` config file.
///
/// Unlike the OAuth Code Assist path (which talks to cloudcode-pa with a free
/// quota tier), an API key authenticates directly against
/// `generativelanguage.googleapis.com` and uses the key's own quota. Preferring
/// the env var keeps it consistent with every other API-key provider in jcode.
pub fn api_key() -> Option<String> {
    for env_key in GEMINI_API_KEY_ENV_VARS {
        if let Some(key) = crate::provider_catalog::load_api_key_from_env_or_config(
            env_key,
            GEMINI_API_KEY_ENV_FILE,
        ) {
            return Some(key);
        }
    }
    None
}

/// True when an official Gemini Developer API key is configured.
pub fn has_api_key() -> bool {
    api_key().is_some()
}

/// True when the `gemini` provider must stay on Code Assist OAuth even though
/// an API key exists (`JCODE_GEMINI_FORCE_OAUTH`, or `[provider]
/// gemini_force_oauth = true`). Explicit environment overrides are applied by
/// the reloadable config loader. `gemini-api` always uses the key.
pub fn force_oauth() -> bool {
    crate::config::config().provider.gemini_force_oauth
}

/// Configured Code Assist project, with explicit environment precedence.
pub fn cloud_project() -> Option<String> {
    crate::config::config()
        .provider
        .gemini_project
        .as_deref()
        .map(str::trim)
        .filter(|project| !project.is_empty())
        .map(str::to_owned)
}

/// True when the `gemini` provider will actually send with an API key: a key
/// is present and OAuth is not pinned. Use this, not `has_api_key`, when the
/// question is "which route will `gemini` take".
pub fn uses_api_key() -> bool {
    !force_oauth() && has_api_key()
}

/// Persist a Gemini Developer API key to the `gemini.env` config file under the
/// canonical `GEMINI_API_KEY` name.
pub fn save_api_key(key: &str) -> Result<()> {
    let key = key.trim();
    if key.is_empty() {
        anyhow::bail!("Gemini API key cannot be empty");
    }
    crate::provider_catalog::save_named_api_key(
        GEMINI_API_KEY_ENV_FILE,
        GEMINI_API_KEY_ENV_VARS[0],
        key,
    )?;
    super::AuthStatus::invalidate_cache();
    Ok(())
}

fn gemini_client_id() -> String {
    jcode_env::var(GEMINI_CLIENT_ID_ENV).unwrap_or_else(|_| GEMINI_CLIENT_ID.to_string())
}

fn gemini_client_secret() -> String {
    jcode_env::var(GEMINI_CLIENT_SECRET_ENV).unwrap_or_else(|_| GEMINI_CLIENT_SECRET.to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeminiCliCommand {
    pub program: String,
    pub args: Vec<String>,
}

impl GeminiCliCommand {
    pub fn display(&self) -> String {
        if self.args.is_empty() {
            self.program.clone()
        } else {
            format!("{} {}", self.program, self.args.join(" "))
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeminiTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

impl GeminiTokens {
    pub fn is_expired(&self) -> bool {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.expires_at <= now_ms + 60_000
    }

    /// Import labels can become the onboarding default. Match AuthStatus without
    /// refreshing the source: a rejected refresh token matters only at renewal.
    pub(crate) fn validate_for_import(&self) -> Result<()> {
        if self.access_token.trim().is_empty() && self.refresh_token.trim().is_empty() {
            anyhow::bail!("Gemini source did not expose a usable access or refresh token.");
        }
        if self.is_expired() {
            super::refresh_state::ensure_refresh_allowed(
                "gemini",
                &self.refresh_token,
                "Sign in again before importing Gemini credentials.",
            )?;
        }
        Ok(())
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
    #[serde(rename = "id")]
    _id: Option<String>,
    email: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GeminiCliOAuthCredentials {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expiry_date: Option<i64>,
    expires_at: Option<i64>,
    expires_in: Option<i64>,
}

/// Resolve the Gemini CLI command from the environment or a sensible default.
///
/// Preference order:
/// 1. `JCODE_GEMINI_CLI_PATH` (supports a full command like `npx @google/gemini-cli`)
/// 2. `gemini` on PATH
/// 3. `npx @google/gemini-cli`
pub fn gemini_cli_command() -> GeminiCliCommand {
    resolve_gemini_cli_command_with(
        jcode_env::var("JCODE_GEMINI_CLI_PATH").ok().as_deref(),
        super::command_exists,
    )
}

/// Resolve just the executable portion for legacy callers.
pub fn gemini_cli_path() -> String {
    gemini_cli_command().program
}

/// Check if a usable Gemini CLI command is available.
pub fn has_gemini_cli() -> bool {
    let resolved = gemini_cli_command();
    super::command_exists(&resolved.program)
}

/// Check if native Gemini OAuth tokens are available (including imported Gemini CLI tokens).
pub fn has_cached_auth() -> bool {
    load_tokens().is_ok()
}

pub fn tokens_path() -> Result<std::path::PathBuf> {
    Ok(crate::storage::jcode_dir()?.join("gemini_oauth.json"))
}

pub fn gemini_cli_oauth_path() -> Result<std::path::PathBuf> {
    crate::storage::user_home_path(".gemini/oauth_creds.json")
}

pub fn gemini_cli_auth_source_exists() -> bool {
    gemini_cli_oauth_path()
        .map(|path| path.exists())
        .unwrap_or(false)
}

pub fn has_unconsented_cli_auth() -> bool {
    gemini_cli_oauth_path()
        .ok()
        .filter(|path| path.exists())
        .map(|path| {
            !crate::config::Config::external_auth_source_allowed_for_path(
                GEMINI_CLI_AUTH_SOURCE_ID,
                &path,
            )
        })
        .unwrap_or(false)
}

pub fn trust_cli_auth_for_future_use() -> Result<()> {
    crate::config::Config::allow_external_auth_source_for_path(
        GEMINI_CLI_AUTH_SOURCE_ID,
        &gemini_cli_oauth_path()?,
    )?;
    super::AuthStatus::invalidate_cache();
    Ok(())
}

pub fn load_tokens() -> Result<GeminiTokens> {
    let native_path = tokens_path()?;
    if native_path.exists() {
        crate::storage::harden_secret_file_permissions(&native_path);
        return crate::storage::read_json(&native_path)
            .with_context(|| format!("Failed to read {}", native_path.display()));
    }

    let cli_path = gemini_cli_oauth_path()?;
    if cli_path.exists()
        && crate::config::Config::external_auth_source_allowed_for_path(
            GEMINI_CLI_AUTH_SOURCE_ID,
            &cli_path,
        )
    {
        let safe_path = crate::storage::validate_external_auth_file(&cli_path)?;
        let raw = std::fs::read_to_string(&safe_path)
            .with_context(|| format!("Failed to read {}", cli_path.display()))?;
        let imported: GeminiCliOAuthCredentials = serde_json::from_str(&raw)
            .with_context(|| format!("Failed to parse {}", cli_path.display()))?;
        let refresh_token = imported
            .refresh_token
            .filter(|value| !value.trim().is_empty());
        let access_token = imported
            .access_token
            .filter(|value| !value.trim().is_empty());
        if let (Some(refresh_token), Some(access_token)) = (refresh_token, access_token) {
            let expires_at = imported
                .expiry_date
                .or(imported.expires_at)
                .or_else(|| {
                    imported.expires_in.map(|expires_in| {
                        chrono::Utc::now().timestamp_millis() + (expires_in * 1000)
                    })
                })
                .unwrap_or_else(|| chrono::Utc::now().timestamp_millis() - 1);
            return Ok(GeminiTokens {
                access_token,
                refresh_token,
                expires_at,
                email: None,
            });
        }
    }

    if let Some(tokens) = crate::auth::external::load_gemini_oauth_tokens() {
        return Ok(GeminiTokens {
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            expires_at: tokens.expires_at,
            email: None,
        });
    }

    anyhow::bail!("No Gemini OAuth tokens found. Run `jcode login --provider gemini`.")
}

pub fn save_tokens(tokens: &GeminiTokens) -> Result<()> {
    let path = tokens_path()?;
    crate::storage::write_json_secret(&path, tokens)?;
    Ok(())
}

pub fn clear_tokens() -> Result<()> {
    let path = tokens_path()?;
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

pub async fn load_or_refresh_tokens() -> Result<GeminiTokens> {
    let tokens = load_tokens()?;
    if tokens.is_expired() {
        refresh_tokens(&tokens).await
    } else {
        Ok(tokens)
    }
}

/// Refresh Gemini OAuth tokens, serialized via the refresh coordinator so
/// concurrent callers do not race the token endpoint and the stored file.
pub async fn refresh_tokens(tokens: &GeminiTokens) -> Result<GeminiTokens> {
    crate::auth::refresh_coordinator::single_flight(
        "gemini".to_string(),
        || load_tokens().ok(),
        |stored: &GeminiTokens| !stored.is_expired(),
        {
            let observed = tokens.clone();
            move |stored: Option<GeminiTokens>| async move {
                let source = stored.unwrap_or(observed);
                refresh_tokens_uncoordinated(&source).await
            }
        },
    )
    .await
}

async fn refresh_tokens_uncoordinated(tokens: &GeminiTokens) -> Result<GeminiTokens> {
    let result: Result<GeminiTokens> = async {
        let refreshed = crate::auth::google_oauth::refresh_access_token(
            "Gemini",
            &gemini_client_id(),
            &gemini_client_secret(),
            &tokens.refresh_token,
            None,
        )
        .await?;
        let refreshed = GeminiTokens {
            access_token: refreshed.access_token,
            refresh_token: refreshed.refresh_token,
            expires_at: refreshed.expires_at_ms,
            email: tokens.email.clone(),
        };
        save_tokens(&refreshed)?;
        Ok(refreshed)
    }
    .await;

    // Shared recorder: a permanently rejected refresh token becomes terminal
    // so background sweeps stop retrying it; transient failures stay retryable.
    crate::auth::refresh_state::record_refresh_outcome("gemini", &tokens.refresh_token, &result);

    result
}

pub async fn login(no_browser: bool) -> Result<GeminiTokens> {
    let (verifier, challenge) = super::oauth::generate_pkce_public();
    let state = super::oauth::generate_state_public();

    if !crate::auth::browser_suppressed(no_browser)
        && let Ok(listener) = super::oauth::bind_callback_listener(0)
    {
        let port = listener.local_addr()?.port();
        let redirect_uri = format!("http://127.0.0.1:{port}/oauth2callback");
        let auth_url = build_web_auth_url(&redirect_uri, &challenge, &state)?;

        eprintln!("\nOpening browser for Gemini login...\n");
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
                "If the page says sign-in succeeded but jcode does not continue within a few seconds, press Ctrl+C and retry with `--no-browser` to use the manual code flow."
            );
            match tokio::time::timeout(
                std::time::Duration::from_secs(300),
                super::oauth::wait_for_callback_async_on_listener(listener, &state),
            )
            .await
            {
                Ok(Ok(code)) => {
                    let tokens = exchange_authorization_code(&code, Some(&verifier), &redirect_uri)
                        .await
                        .context("Gemini token exchange failed")?;
                    save_tokens(&tokens)?;
                    return Ok(tokens);
                }
                Ok(Err(err)) => {
                    eprintln!(
                        "Automatic callback failed ({err}). Falling back to manual auth code entry."
                    );
                }
                Err(_) => {
                    eprintln!(
                        "Timed out waiting for callback. Falling back to manual auth code entry."
                    );
                }
            }
        } else {
            eprintln!(
                "Couldn't open a browser on this machine. Falling back to manual auth code entry.\n"
            );
        }
    }

    manual_login(&verifier, &challenge, &state, no_browser).await
}

async fn manual_login(
    verifier: &str,
    challenge: &str,
    state: &str,
    no_browser: bool,
) -> Result<GeminiTokens> {
    if !io::stdin().is_terminal() {
        anyhow::bail!(
            "Gemini login needs an interactive terminal for manual code entry. Re-run in an interactive terminal."
        );
    }

    let auth_url = build_manual_auth_url(GEMINI_MANUAL_REDIRECT_URI, challenge, state)?;
    eprintln!("\nManual Gemini auth required.\n");
    eprintln!("Open this URL in your browser:\n\n{}\n", auth_url);
    if let Some(qr) = crate::auth::login_ui::qr_section(
        &auth_url,
        "Scan this QR on another device if needed:",
        "    ",
        crate::auth::browser_suppressed(no_browser),
    ) {
        eprintln!("{qr}\n");
    }
    if !crate::auth::browser_suppressed(no_browser) {
        let _ = crate::companion_client::open_url(&auth_url);
    }
    eprintln!("After approving access, Google will show an authorization code. Paste it below.\n");
    eprint!("Authorization code: ");
    io::stdout().flush()?;
    let code = crate::auth::login_ui::read_secret_line()?;
    if code.trim().is_empty() {
        anyhow::bail!("No authorization code provided.");
    }

    let tokens = exchange_authorization_code(&code, Some(verifier), GEMINI_MANUAL_REDIRECT_URI)
        .await
        .context("Gemini token exchange failed")?;
    save_tokens(&tokens)?;
    Ok(tokens)
}

pub async fn exchange_callback_input(
    verifier: &str,
    input: &str,
    expected_state: Option<&str>,
    redirect_uri: &str,
) -> Result<GeminiTokens> {
    let code = resolve_callback_or_manual_code(input, expected_state)?;

    let tokens = exchange_authorization_code(&code, Some(verifier), redirect_uri).await?;
    save_tokens(&tokens)?;
    Ok(tokens)
}

fn resolve_callback_or_manual_code(input: &str, expected_state: Option<&str>) -> Result<String> {
    let trimmed = input.trim();
    if let Some(expected_state) = expected_state
        && looks_like_callback_input(trimmed)
    {
        let (code, callback_state) = crate::auth::oauth::parse_callback_input_with_state(trimmed)?;
        if callback_state != expected_state {
            anyhow::bail!(
                "OAuth state mismatch. Start Gemini login again and use the latest callback URL."
            );
        }
        return Ok(code);
    }

    Ok(trimmed.to_string())
}

fn looks_like_callback_input(input: &str) -> bool {
    let input = input.trim();
    input.starts_with("http://")
        || input.starts_with("https://")
        || input.starts_with('?')
        || input.contains("code=")
        || input.contains("state=")
}

pub async fn exchange_callback_code(
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<GeminiTokens> {
    let tokens = exchange_authorization_code(code, Some(verifier), redirect_uri).await?;
    save_tokens(&tokens)?;
    Ok(tokens)
}

fn authorization_code_request(
    client: &reqwest::Client,
    client_id: String,
    client_secret: String,
    code: &str,
    verifier: Option<&str>,
    redirect_uri: &str,
) -> reqwest::RequestBuilder {
    let mut form = vec![
        ("grant_type", "authorization_code".to_string()),
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("code", code.trim().to_string()),
        ("redirect_uri", redirect_uri.to_string()),
    ];
    if let Some(verifier) = verifier {
        form.push(("code_verifier", verifier.to_string()));
    }
    let request = client.post(GOOGLE_TOKEN_URL).form(&form);
    // reqwest serializes the form eagerly. Release its owned source strings
    // before the request can wait on network I/O.
    drop(form);
    request
}

async fn exchange_authorization_code(
    code: &str,
    verifier: Option<&str>,
    redirect_uri: &str,
) -> Result<GeminiTokens> {
    let client = crate::provider::shared_http_client();
    let resp = authorization_code_request(
        &client,
        gemini_client_id(),
        gemini_client_secret(),
        code,
        verifier,
        redirect_uri,
    )
    .send()
    .await
    .context("Failed to exchange Gemini authorization code")?;

    if !resp.status().is_success() {
        let body = crate::util::http_error_body(resp, "HTTP error").await;
        anyhow::bail!("Gemini token exchange failed: {}", body.trim());
    }

    let token_resp: GoogleTokenResponse = resp
        .json()
        .await
        .context("Failed to parse Gemini token exchange response")?;

    let refresh_token = token_resp.refresh_token.ok_or_else(|| {
        anyhow::anyhow!(
            "No refresh token received. Revoke access at https://myaccount.google.com/permissions and try again."
        )
    })?;

    let email = fetch_email(&token_resp.access_token).await.ok();
    Ok(GeminiTokens {
        access_token: token_resp.access_token,
        refresh_token,
        expires_at: chrono::Utc::now().timestamp_millis() + (token_resp.expires_in * 1000),
        email,
    })
}

pub async fn fetch_email(access_token: &str) -> Result<String> {
    let client = crate::provider::shared_http_client();
    let resp = client
        .get(GOOGLE_USERINFO_URL)
        .bearer_auth(access_token)
        .send()
        .await
        .context("Failed to fetch Gemini Google profile")?;

    if !resp.status().is_success() {
        let body = crate::util::http_error_body(resp, "HTTP error").await;
        anyhow::bail!("Failed to fetch Gemini Google profile: {}", body.trim());
    }

    let profile: GoogleUserInfo = resp
        .json()
        .await
        .context("Failed to parse Gemini Google profile")?;
    profile
        .email
        .filter(|email| !email.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("Google profile did not include an email address"))
}

pub fn build_web_auth_url(redirect_uri: &str, challenge: &str, state: &str) -> Result<String> {
    let scope = GEMINI_SCOPES.join(" ");
    let client_id = gemini_client_id();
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

pub fn build_manual_auth_url(redirect_uri: &str, challenge: &str, state: &str) -> Result<String> {
    let scope = GEMINI_SCOPES.join(" ");
    let client_id = gemini_client_id();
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

fn resolve_gemini_cli_command_with<F>(env_spec: Option<&str>, command_exists: F) -> GeminiCliCommand
where
    F: Fn(&str) -> bool,
{
    if let Some(spec) = env_spec.and_then(parse_command_spec) {
        return GeminiCliCommand {
            program: spec[0].clone(),
            args: spec[1..].to_vec(),
        };
    }

    if command_exists("gemini") {
        return GeminiCliCommand {
            program: "gemini".to_string(),
            args: Vec::new(),
        };
    }

    if command_exists("npx") {
        return GeminiCliCommand {
            program: "npx".to_string(),
            args: vec!["@google/gemini-cli".to_string()],
        };
    }

    GeminiCliCommand {
        program: "gemini".to_string(),
        args: Vec::new(),
    }
}

fn parse_command_spec(raw: &str) -> Option<Vec<String>> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }

    let mut parts = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;

    for ch in raw.chars() {
        if escape {
            current.push(ch);
            escape = false;
            continue;
        }

        match ch {
            '\\' if !in_single => escape = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            c if c.is_whitespace() && !in_single && !in_double => {
                if !current.is_empty() {
                    parts.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }

    if escape {
        current.push('\\');
    }

    if !current.is_empty() {
        parts.push(current);
    }

    if parts.is_empty() { None } else { Some(parts) }
}

#[cfg(test)]
#[path = "gemini_tests.rs"]
mod tests;

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod authorization_code_request_tests {
    use super::*;

    #[test]
    fn serialized_exchange_survives_source_release() {
        for verifier in [None, Some("verifier +/&=")] {
            let builder = {
                let client = reqwest::Client::new();
                let code = String::from(" \tcode +/&=\n");
                let redirect = String::from("http://localhost/callback?x=1&y=2");
                let verifier = verifier.map(str::to_owned);
                authorization_code_request(
                    &client,
                    "test-client +".to_owned(),
                    "test-secret &=+".to_owned(),
                    &code,
                    verifier.as_deref(),
                    &redirect,
                )
            };
            // Build only after the helper's form and all caller inputs are gone.
            // No request is sent and no credentials or environment are read.
            let request = builder.build().unwrap();
            assert_eq!(request.method(), reqwest::Method::POST);
            assert_eq!(request.url().as_str(), GOOGLE_TOKEN_URL);
            assert_eq!(
                request.headers()[reqwest::header::CONTENT_TYPE],
                "application/x-www-form-urlencoded"
            );
            let mut expected = String::from(
                "grant_type=authorization_code&client_id=test-client+%2B&client_secret=test-secret+%26%3D%2B&code=code+%2B%2F%26%3D&redirect_uri=http%3A%2F%2Flocalhost%2Fcallback%3Fx%3D1%26y%3D2",
            );
            if verifier.is_some() {
                expected.push_str("&code_verifier=verifier+%2B%2F%26%3D");
            }
            assert_eq!(
                request.body().unwrap().as_bytes().unwrap(),
                expected.as_bytes()
            );
        }
    }
}

/// A fresh Google id token for the stored Gemini login, for proving its email
/// to the Jcode account service. Refreshes (Google does not rotate refresh
/// tokens for this grant, but a rotated one is saved anyway).
pub async fn fresh_id_token() -> Result<(Option<String>, String)> {
    let tokens = load_tokens()?;
    let refreshed = crate::auth::google_oauth::refresh_access_token(
        "Gemini",
        &gemini_client_id(),
        &gemini_client_secret(),
        &tokens.refresh_token,
        None,
    )
    .await?;
    let id_token = refreshed
        .id_token
        .clone()
        .ok_or_else(|| anyhow::anyhow!("Gemini refresh returned no id token"))?;
    save_tokens(&GeminiTokens {
        access_token: refreshed.access_token,
        refresh_token: refreshed.refresh_token,
        expires_at: refreshed.expires_at_ms,
        email: tokens.email.clone(),
    })?;
    Ok((tokens.email, id_token))
}
