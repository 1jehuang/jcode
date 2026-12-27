//! Banked Codex resets, using the same contract as openai/codex's backend-client
//! `client/rate_limit_resets.rs`. These are earned, single-use resets, not API credits.
//! Preparation is read-only. Redemption requires confirmation or explicit auto-reset opt-in.

use super::*;
use serde::{Deserialize, Serialize};

const RESET_CREDITS_URL: &str = "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits";

/// Serialize automatic redemption across agents, then recheck quota under the
/// lock. A failed or uncertain POST must not spend another grant on retry.
pub(crate) async fn auto_reset_weekly_usage(account_label: Option<String>) -> Result<bool> {
    let credentials = match account_label.as_deref() {
        Some(label) => auth::codex::load_credentials_for_account(label),
        None => auth::codex::load_oauth_credentials(),
    }
    .context("Automatic banked resets require the selected OAuth account")?;
    use sha2::{Digest, Sha256};
    let scope = format!(
        "openai-auto-banked-reset:{}:{}",
        credentials.account_id.as_deref().unwrap_or("default"),
        account_label.as_deref().unwrap_or("default")
    );
    let _shared = super::disk_cache::lock_probe(&scope).await?;
    let receipts = crate::storage::jcode_dir()?.join("auto_reset_receipts");
    std::fs::create_dir_all(&receipts)?;
    let receipt_path = receipts.join(format!(
        "{}.json",
        hex::encode(Sha256::digest(scope.as_bytes()))
    ));
    let now = chrono::Utc::now().timestamp();
    if let Some(restored) = recent_auto_reset(&receipt_path, now)? {
        // A receipt suppresses another spend, not a later denial.
        return Ok(restored && apply_shared_reset(account_label.as_deref(), None).await);
    }
    invalidate_openai_usage_cache(account_label.as_deref()).await;
    let report = fetch_openai_usage_for_account(
        "OpenAI (ChatGPT)".into(),
        credentials,
        account_label.as_deref(),
    )
    .await;
    let usage = openai_usage_data_from_provider_report(&report);
    if !auto_reset_eligible(&usage, account_label.as_deref()) {
        return Ok(false);
    }
    let Some(pending) = prepare_openai_usage_reset_for_account(account_label.clone()).await? else {
        return Ok(false);
    };
    // Persist before POST so cancellation or process exit cannot immediately
    // redeem another grant. A malformed receipt fails closed on the next call.
    write_auto_reset_receipt(&receipt_path, now, false)?;
    let outcome = consume_openai_usage_reset(&pending).await?;
    crate::logging::info(&format!("Automatic banked reset: {}", outcome.message()));
    let restored = outcome.redeemed_now();
    write_auto_reset_receipt(&receipt_path, now, restored)?;
    Ok(restored)
}

fn recent_auto_reset(path: &std::path::Path, now: i64) -> Result<Option<bool>> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let (at, restored): (i64, bool) = serde_json::from_slice(&bytes)
                .context("Invalid automatic reset receipt, refusing to spend another reset")?;
            Ok((now.saturating_sub(at) < 300).then_some(restored))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn write_auto_reset_receipt(path: &std::path::Path, now: i64, restored: bool) -> Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(&serde_json::to_vec(&(now, restored))?)?;
    file.sync_all()?;
    Ok(())
}

fn auto_reset_eligible(usage: &OpenAIUsageData, label: Option<&str>) -> bool {
    usage
        .seven_day
        .as_ref()
        .is_some_and(|window| window.usage_ratio >= 1.0)
        && (usage.hard_limit_reached
            || usage
                .openai_reset_credits
                .as_ref()
                .is_some_and(|credits| credits.ordinary_usage_allowed == Some(false)))
        && usage.banked_reset_available_for_account(label)
}

#[derive(Debug, Deserialize)]
struct ResetCredits {
    available_count: u64,
    credits: Vec<ResetCredit>,
}

#[derive(Debug, Deserialize)]
struct ResetCredit {
    id: String,
    status: String,
    reset_type: String,
    expires_at: Option<String>,
    title: Option<String>,
    description: Option<String>,
}

/// Only reads credit metadata. This path never prepares or redeems a reset.
pub(super) async fn fetch_available_expirations(
    client: &reqwest::Client,
    credentials: &auth::codex::CodexCredentials,
) -> Result<Vec<Option<String>>> {
    fetch_available_expirations_at(client, RESET_CREDITS_URL, credentials).await
}

async fn fetch_available_expirations_at(
    client: &reqwest::Client,
    url: &str,
    credentials: &auth::codex::CodexCredentials,
) -> Result<Vec<Option<String>>> {
    let response = authorize(client.get(url), credentials)
        .timeout(Duration::from_secs(10))
        .send()
        .await?;
    let credits: ResetCredits = decode_response(response).await?;
    Ok(available_expirations(&credits, chrono::Utc::now()))
}

fn available_expirations(
    credits: &ResetCredits,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<Option<String>> {
    credits
        .credits
        .iter()
        .filter(|credit| credit.status == "available" && !credit.id.is_empty())
        .filter(|credit| {
            credit.expires_at.as_deref().is_none_or(|expiry| {
                chrono::DateTime::parse_from_rfc3339(expiry).map_or(true, |expiry| expiry > now)
            })
        })
        .take(credits.available_count.try_into().unwrap_or(usize::MAX))
        .map(|credit| {
            credit
                .expires_at
                .as_deref()
                .and_then(|expiry| chrono::DateTime::parse_from_rfc3339(expiry).ok())
                .map(|expiry| expiry.to_rfc3339())
        })
        .collect()
}

/// A confirmation pins the account, credit and idempotency key. In particular,
/// switching accounts while the prompt is visible cannot spend a different reset.
#[derive(Clone)]
pub struct PendingOpenAiUsageReset {
    credentials: auth::codex::CodexCredentials,
    account_label: Option<String>,
    account_display: String,
    credit_id: String,
    title: String,
    description: Option<String>,
    expires_at: Option<String>,
    available_count: u64,
    available_expirations: Vec<Option<String>>,
    redeem_request_id: String,
}

// Never expose bearer or refresh tokens in TUI state/debug output.
impl std::fmt::Debug for PendingOpenAiUsageReset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingOpenAiUsageReset")
            .field("account", &self.account_display)
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

impl PendingOpenAiUsageReset {
    pub fn account_label(&self) -> Option<&str> {
        self.account_label.as_deref()
    }

    /// Human-readable account identity, safe to display.
    pub fn account_display(&self) -> &str {
        &self.account_display
    }

    /// Review lines for graphical clients: the same facts as
    /// [`Self::confirmation_message`] without the TUI command hints.
    pub fn confirmation_details(&self) -> Vec<String> {
        let mut lines = vec![
            format!("{} banked reset(s) available", self.available_count),
            format!("Selected: {}", self.title),
        ];
        if let Some(description) = &self.description {
            lines.push(display_text(description));
        }
        if let Some(expiry) = &self.expires_at {
            lines.push(format!("Selected reset expires: {}", display_text(expiry)));
        }
        lines
    }

    pub fn confirmation_message(&self) -> String {
        let mut message = format!(
            "OpenAI account: {}\n{} banked usage reset(s) available.\nSelected: {}",
            self.account_display, self.available_count, self.title,
        );
        for (index, expiry) in self.available_expirations.iter().enumerate() {
            let expiry = expiry
                .as_deref()
                .map(display_text)
                .unwrap_or_else(|| "unknown".into());
            message.push_str(&format!("\nReset {} expires: {}", index + 1, expiry));
        }
        let missing = self
            .available_count
            .saturating_sub(self.available_expirations.len() as u64);
        if missing > 0 {
            message.push_str(&format!("\nExpiry unknown for {missing} other reset(s)"));
        }
        if let Some(description) = &self.description {
            message.push_str(&format!("\n{}", display_text(description)));
        }
        if let Some(expiry) = &self.expires_at {
            message.push_str(&format!("\nExpires: {}", display_text(expiry)));
        }
        message.push_str(
            "\nThis spends one banked reset and cannot be undone. It does not buy credits or increase your plan limits.\nConfirm: /reset usage limits openai confirm\nCancel: /reset usage limits openai cancel",
        );
        message
    }
}

fn display_text(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(500)
        .collect()
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ResetCode {
    Reset,
    NothingToReset,
    NoCredit,
    AlreadyRedeemed,
}

#[derive(Debug, Deserialize)]
pub struct OpenAiUsageResetOutcome {
    code: ResetCode,
    #[serde(default)]
    windows_reset: u64,
}

impl OpenAiUsageResetOutcome {
    /// A replay acknowledges an earlier spend but cannot establish fresh headroom.
    pub fn redeemed_now(&self) -> bool {
        self.code == ResetCode::Reset
    }

    pub fn restored(&self) -> bool {
        matches!(self.code, ResetCode::Reset | ResetCode::AlreadyRedeemed)
    }

    pub fn message(&self) -> String {
        match self.code {
            ResetCode::Reset => format!(
                "OpenAI usage limits reset ({} window(s)). One banked reset was redeemed. Use /usage to view current limits.",
                self.windows_reset,
            ),
            ResetCode::NothingToReset =>
                "OpenAI reports nothing to reset. No banked reset was spent.".to_string(),
            ResetCode::NoCredit =>
                "OpenAI reports no banked reset available. No reset was applied.".to_string(),
            ResetCode::AlreadyRedeemed =>
                "This OpenAI banked reset was already redeemed. No additional reset was spent. Use /usage to check current limits.".to_string(),
        }
    }
}

#[derive(Serialize)]
struct ConsumeRequest<'a> {
    redeem_request_id: &'a str,
    credit_id: &'a str,
}

fn reset_client() -> Result<reqwest::Client> {
    // Do not follow redirects with credentials or retry a mutation automatically.
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("Could not create the OpenAI reset client")
}

fn authorize(
    request: reqwest::RequestBuilder,
    credentials: &auth::codex::CodexCredentials,
) -> reqwest::RequestBuilder {
    let request = request
        .bearer_auth(&credentials.access_token)
        .header("Accept", "application/json");
    if let Some(account_id) = &credentials.account_id {
        request.header("chatgpt-account-id", account_id)
    } else {
        request
    }
}

async fn decode_response<T: serde::de::DeserializeOwned>(response: reqwest::Response) -> Result<T> {
    let status = response.status();
    if !status.is_success() {
        // Raw server bodies may contain sensitive account information or HTML.
        let hint = match status.as_u16() {
            401 => "Sign in again with /login openai.",
            403 => "This account may not be eligible for banked resets.",
            404 => "Banked resets are not available from this OpenAI endpoint.",
            429 => "OpenAI is rate limiting requests. Try again later.",
            _ => "Check your connection and try again later.",
        };
        anyhow::bail!(
            "OpenAI banked reset request failed (HTTP {}). {}",
            status.as_u16(),
            hint
        );
    }
    response
        .json()
        .await
        .context("Unrecognized OpenAI banked reset response")
}

/// Read banked reset availability for the active OpenAI OAuth account. Never POSTs.
pub async fn prepare_openai_usage_reset() -> Result<Option<PendingOpenAiUsageReset>> {
    prepare_openai_usage_reset_for_account(auth::codex::active_account_label()).await
}

/// Read banked reset availability for one OpenAI OAuth login. `None` is the
/// default (unlabelled) login. Never POSTs, and never falls back to another
/// account, so a confirmation always spends a reset from the named login.
pub async fn prepare_openai_usage_reset_for_account(
    account_label: Option<String>,
) -> Result<Option<PendingOpenAiUsageReset>> {
    // An explicit account must never silently fall back to another login or an API key.
    let mut credentials = match account_label.as_deref() {
        Some(label) => auth::codex::load_credentials_for_account(label),
        None => auth::codex::load_oauth_credentials(),
    }
    .context("Banked resets require an OpenAI ChatGPT login. Use /login openai (API keys are not supported).")?;
    if credentials.access_token.is_empty()
        || (credentials.refresh_token.is_empty() && credentials.id_token.is_none())
    {
        anyhow::bail!("Banked resets require a ChatGPT OAuth login. Use /login openai.");
    }
    if credentials
        .expires_at
        .is_some_and(|expiry| expiry < chrono::Utc::now().timestamp_millis() + 300_000)
        && !credentials.refresh_token.is_empty()
    {
        let refreshed = match account_label.as_deref() {
            Some(label) => {
                auth::oauth::refresh_openai_tokens_for_account(&credentials.refresh_token, label)
                    .await
            }
            None => auth::oauth::refresh_openai_tokens(&credentials.refresh_token).await,
        }
        .context("Could not refresh OpenAI login. Use /login openai.")?;
        credentials.access_token = refreshed.access_token;
        credentials.refresh_token = refreshed.refresh_token;
        credentials.id_token = refreshed.id_token.or(credentials.id_token);
        credentials.expires_at = Some(refreshed.expires_at);
    }
    credentials.account_id = credentials.account_id.or_else(|| {
        credentials
            .id_token
            .as_deref()
            .and_then(auth::codex::extract_account_id)
    });
    let email = credentials
        .id_token
        .as_deref()
        .and_then(auth::codex::extract_email);
    let account_display = match (account_label.as_deref(), email) {
        (_, Some(email)) => display_text(&crate::auth::account_store::mask_email(&email)),
        (Some(label), None) => display_text(&crate::auth::account_store::provider_account_name(
            "openai", label,
        )),
        (None, None) => credentials
            .account_id
            .as_deref()
            .map(display_text)
            .unwrap_or_else(|| "current ChatGPT login".into()),
    };
    prepare_with_credentials(
        &reset_client()?,
        RESET_CREDITS_URL,
        credentials,
        account_label,
        account_display,
    )
    .await
}

async fn prepare_with_credentials(
    client: &reqwest::Client,
    url: &str,
    credentials: auth::codex::CodexCredentials,
    account_label: Option<String>,
    account_display: String,
) -> Result<Option<PendingOpenAiUsageReset>> {
    let response = authorize(client.get(url), &credentials)
        .send()
        .await
        .context("Could not check OpenAI banked resets")?;
    let credits: ResetCredits = decode_response(response).await?;
    if credits.available_count == 0 {
        return Ok(None);
    }
    let now = chrono::Utc::now();
    let available_expirations = available_expirations(&credits, now);
    let credit = credits
        .credits
        .into_iter()
        .filter(|credit| credit.status == "available" && !credit.id.is_empty())
        .filter(|credit| {
            credit.expires_at.as_deref().is_none_or(|expiry| {
                chrono::DateTime::parse_from_rfc3339(expiry).is_ok_and(|expiry| expiry > now)
            })
        })
        // Spend the soonest-expiring credit first, with non-expiring credits last.
        .min_by_key(|credit| {
            credit
                .expires_at
                .as_deref()
                .and_then(|expiry| chrono::DateTime::parse_from_rfc3339(expiry).ok())
                .map(|expiry| expiry.timestamp())
                .unwrap_or(i64::MAX)
        });
    let Some(credit) = credit else {
        anyhow::bail!(
            "OpenAI reports banked resets, but none can currently be selected. Check https://chatgpt.com/codex/settings/usage."
        );
    };
    Ok(Some(PendingOpenAiUsageReset {
        credentials,
        account_label,
        account_display,
        credit_id: credit.id,
        title: display_text(credit.title.as_deref().unwrap_or(&credit.reset_type)),
        description: credit.description,
        expires_at: credit.expires_at,
        available_count: credits.available_count,
        available_expirations,
        redeem_request_id: uuid::Uuid::new_v4().to_string(),
    }))
}

/// Spend exactly the credit the user confirmed. Keep `pending` on errors and reuse
/// it for retries: a timed-out POST may already have succeeded on the server.
pub async fn consume_openai_usage_reset(
    pending: &PendingOpenAiUsageReset,
) -> Result<OpenAiUsageResetOutcome> {
    // Date both native and durable recovery at the start, not after the POST:
    // another request can encounter a new denial before our response arrives.
    let started = Instant::now();
    let redemption = openai_quota::Observation::redeemed();
    let result = consume_with_client(&reset_client()?, RESET_CREDITS_URL, pending).await;
    // Recheck even after a timeout, but don't assume an uncertain or refused
    // redemption restored headroom before the next authoritative observation.
    let label = pending.account_label.as_deref();
    let reset = result
        .as_ref()
        .is_ok_and(OpenAiUsageResetOutcome::redeemed_now)
        .then_some(redemption);
    super::cache::invalidate_openai_report(&pending.credentials.access_token, label, reset);
    if reset.is_some() {
        crate::provider::models::clear_quota_unavailability_after_reset("openai", label, started);
    }
    clear_active_usage_cell(label).await;
    result
}

/// Explicitly invalidate quota for this login, never unrelated cooldowns.
pub async fn invalidate_openai_usage_reset_state(account_label: Option<&str>) {
    let started = Instant::now();
    super::cache::invalidate_openai_usage_after_reset("", account_label);
    crate::provider::models::clear_quota_unavailability_after_reset(
        "openai",
        account_label,
        started,
    );
    clear_active_usage_cell(account_label).await;
}

/// A daemon notification can arrive after another denial. Prefer the original
/// shared observation, not the time this process received the notification.
pub async fn apply_openai_usage_reset_notification(account_label: Option<&str>) {
    apply_shared_reset(account_label, Some(Instant::now())).await;
}

async fn apply_shared_reset(account_label: Option<&str>, received: Option<Instant>) -> bool {
    let key = openai_usage_cache_key("", account_label);
    let shared = openai_quota::saved_key(&key)
        .then(|| openai_quota::load().remove(&key))
        .flatten();
    let recovery = if let Some(observation) = shared {
        super::cache::invalidate_openai_report("", account_label, Some(observation));
        // Re-read the merged result: either process may have seen a later wall.
        account_label
            .and_then(|label| openai_routing_quota(label).1)
            .and_then(|at| {
                let now = Instant::now();
                let wall = std::time::UNIX_EPOCH.checked_add(Duration::from_millis(at))?;
                now.checked_sub(wall.elapsed().ok()?)
            })
    } else if received.is_some() {
        // Compatibility with unlabelled logins and clients predating shared evidence.
        super::cache::invalidate_openai_usage_after_reset("", account_label);
        received
    } else {
        // A cached receipt alone cannot establish that quota is still available.
        super::cache::invalidate_openai_report("", account_label, None);
        None
    };
    if let Some(started) = recovery {
        crate::provider::models::clear_quota_unavailability_after_reset(
            "openai",
            account_label,
            started,
        );
    }
    clear_active_usage_cell(account_label).await;
    recovery.is_some()
        && crate::provider::provider_unavailability_detail_for_account_label(
            "openai",
            account_label,
        )
        .is_none()
}

/// Force the next read-only quota check to fetch fresh data after a hard limit.
/// Unlike reset completion, this deliberately preserves provider cooldowns.
pub async fn invalidate_openai_usage_cache(account_label: Option<&str>) {
    super::cache::invalidate_openai_report("", account_label, None);
    clear_active_usage_cell(account_label).await;
}

async fn clear_active_usage_cell(account_label: Option<&str>) {
    if auth::codex::active_account_label().as_deref() == account_label {
        *get_openai_usage_cell().await.write().await = OpenAIUsageData::default();
    }
}

async fn consume_with_client(
    client: &reqwest::Client,
    url: &str,
    pending: &PendingOpenAiUsageReset,
) -> Result<OpenAiUsageResetOutcome> {
    let request = authorize(client.post(format!("{url}/consume")), &pending.credentials).json(
        &ConsumeRequest {
            redeem_request_id: &pending.redeem_request_id,
            credit_id: &pending.credit_id,
        },
    );
    let result = async {
        let response = request
            .send()
            .await
            .context("Could not receive OpenAI reset result")?;
        decode_response(response).await
    }
    .await;
    result.map_err(|error: anyhow::Error| anyhow::anyhow!(
        "{error:#}\nThe reset outcome may be uncertain. Check /usage. To retry this SAME redemption safely, use /reset usage limits openai confirm."
    ))
}

#[cfg(test)]
mod tests;
