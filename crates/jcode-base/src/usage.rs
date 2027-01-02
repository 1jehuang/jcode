//! Subscription usage tracking.
//!
//! Fetches usage information from Anthropic's OAuth usage endpoint and OpenAI's ChatGPT wham/usage endpoint.

use crate::auth;
mod accessors;
mod account_fetch;
pub use account_fetch::fetch_oauth_account_usage;
mod anthropic_fable_reset;
mod anthropic_reset;
pub(crate) use anthropic_fable_reset::auto_reset_fable_usage;
mod anthropic_response;
pub(crate) use anthropic_response::invalidate_auth_failure as invalidate_anthropic_usage_auth_failure;
pub use anthropic_response::{
    anthropic_response_quota_reset_unix_ms, record_anthropic_response_limits,
};
mod antigravity;
mod api_keys;
mod banked;
pub use banked::{AccountBankedResets, cached_account_banked_resets};
mod cache;
mod credential_keys;
#[cfg(test)]
pub(crate) fn anthropic_usage_cache_key_for_test(access_token: &str) -> String {
    credential_keys::anthropic_usage_cache_key(access_token, None)
}
pub(crate) use credential_keys::{
    carry_anthropic_usage_across_token_refresh,
    observe_selected_key as observe_anthropic_usage_key, update_anthropic_usage_credentials,
};
mod disk_cache;
mod display;
mod flight;
mod local_activity;
pub use local_activity::is_local_usage_detail;
mod model;
mod openai_helpers;
mod openai_quota;
pub use openai_quota::record_openai_quota_denial;
mod openai_reset;
pub(crate) use openai_reset::auto_reset_weekly_usage;
mod provider_fetch;
mod remote_accounts;
mod startup_snapshot;
pub use accessors::*;
pub use anthropic_reset::{
    AnthropicLimitResetOffer, AnthropicLimitResetOutcome, AnthropicLimitResetUnavailable,
    PendingAnthropicLimitReset, consume_anthropic_limit_reset,
    invalidate_anthropic_usage_reset_state, prepare_anthropic_limit_reset,
};
use api_keys::enqueue_api_key_usage_tasks;
pub(crate) use cache::forget_openai_login;
pub(crate) use cache::request_account_exhausted;
#[cfg(test)]
pub(crate) use cache::store_openai_usage;
use cache::*;
pub use cache::{
    account_exhaustion_reset_unix_ms, account_known_exhausted, cached_account_usage_snapshot,
    cached_account_usage_status_snapshot, hydrate_openai_quota, hydrate_persisted_account_usage,
    openai_quota_observation, openai_routing_quota, routing_usage_generation,
};
pub use disk_cache::{
    export_last_good as export_limits_snapshot, import_last_good as import_limits_snapshot,
};
pub use jcode_usage_types::{
    OpenAiCredits, OpenAiResetCredits, ProviderUsage, ProviderUsageProgress, UsageLimit,
};
pub use model::*;
pub use openai_reset::{
    OpenAiUsageResetOutcome, PendingOpenAiUsageReset, apply_openai_usage_reset_notification,
    consume_openai_usage_reset, invalidate_openai_usage_cache, invalidate_openai_usage_reset_state,
    prepare_openai_usage_reset, prepare_openai_usage_reset_for_account,
};
use provider_fetch::*;
pub use remote_accounts::{
    clear_remote_account_usage, remote_account_banked_resets, remote_account_list,
    remote_account_usage_received, set_remote_account_usage,
};
pub use startup_snapshot::{
    AccountUsageStartupPublisher, hydrate_remote_account_usage,
    hydrate_remote_account_usage_for_generation,
};

use anyhow::{Context, Result};
pub use display::{format_reset_time, format_usage_bar};
use display::{format_token_count, humanize_key, provider_usage_cache_is_fresh};
use openai_helpers::{parse_openai_usage_payload, usage_percent_to_ratio};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

/// Usage API endpoint
const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage?at_wall=1&skip_spend=1";

/// OpenAI ChatGPT usage endpoint
const OPENAI_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";

/// Cache duration (refresh every 5 minutes - usage data is slow-changing)
const CACHE_DURATION: Duration = Duration::from_secs(300);

/// Conservative Anthropic polling policy, not a provider-guaranteed allowance.
const ANTHROPIC_CACHE_DURATION: Duration = Duration::from_secs(900);

/// Error backoff duration (wait 5 minutes before retrying after auth/credential errors)
const ERROR_BACKOFF: Duration = Duration::from_secs(300);

/// Network/transport failures (no HTTP response) are usually momentary, so
/// retry them much sooner than auth or API errors.
const TRANSPORT_ERROR_BACKOFF: Duration = Duration::from_secs(30);

/// How long a last-good OpenAI snapshot may stand in for a failed transport probe.
const TRANSPORT_LAST_GOOD_MAX_AGE: Duration = Duration::from_secs(900);

/// Prefix of OpenAI usage errors where the request never got an HTTP response.
const TRANSPORT_ERROR_PREFIX: &str = "Failed to fetch: ";

/// In-request retry delays for transport failures before giving up.
const TRANSIENT_RETRY_DELAYS_MS: [u64; 2] = [500, 1500];

/// Rate limit backoff duration (wait 15 minutes before retrying after 429 errors)
const RATE_LIMIT_BACKOFF: Duration = Duration::from_secs(900);

/// Minimum interval between /usage command fetches (per provider).
const PROVIDER_USAGE_CACHE_TTL: Duration = Duration::from_secs(120);

/// Cache provider probes only. Local activity is projected on every read, not
/// written back with a fresh timestamp or copied between different homes.
struct ProviderUsageCache {
    home: std::path::PathBuf,
    fetched_at: Instant,
    reports: Vec<ProviderUsage>,
}

static PROVIDER_USAGE_CACHE: std::sync::Mutex<Option<ProviderUsageCache>> =
    std::sync::Mutex::new(None);

fn provider_cache_home() -> Option<std::path::PathBuf> {
    match crate::storage::jcode_dir() {
        Ok(home) => Some(home),
        Err(error) => {
            crate::logging::warn(&format!("Skipping provider usage cache: {error}"));
            None
        }
    }
}

fn cached_provider_reports(home: Option<&std::path::Path>) -> (Vec<ProviderUsage>, bool) {
    let Ok(cache) = PROVIDER_USAGE_CACHE.lock() else {
        return Default::default();
    };
    let Some(cache) = cache
        .as_ref()
        .filter(|cache| Some(cache.home.as_path()) == home)
    else {
        return Default::default();
    };
    let now = Instant::now();
    let fresh = !cache.reports.is_empty()
        && cache
            .reports
            .iter()
            .all(|report| provider_usage_cache_is_fresh(now, cache.fetched_at, report));
    (cache.reports.clone(), fresh)
}

async fn fetch_anthropic_usage_data(access_token: String, cache_key: String) -> Result<UsageData> {
    flight::fetch(cache_key.clone(), || {
        fetch_anthropic_usage_data_uncached(access_token, cache_key, USAGE_URL)
    })
    .await
}

async fn fetch_anthropic_usage_data_uncached(
    access_token: String,
    cache_key: String,
    url: &str,
) -> Result<UsageData> {
    let mut request_log = flight::RequestLog::new(&cache_key);
    let probe_started = Instant::now();
    let client = crate::provider::shared_http_client();
    let response = crate::provider::anthropic::apply_oauth_attribution_headers(
        client
            .get(url)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header(
                "User-Agent",
                crate::provider::anthropic::CLAUDE_CLI_USER_AGENT,
            )
            .header("Authorization", format!("Bearer {}", access_token))
            .header("anthropic-beta", "oauth-2025-04-20"),
        &crate::provider::anthropic::new_oauth_request_id(),
    )
    .send()
    .await;

    let response = match response {
        Ok(response) => response,
        Err(e) => {
            return cache_anthropic_usage_failure(
                cache_key,
                format!("Failed to fetch usage data: {}", e),
            );
        }
    };

    request_log.received(
        response.status().as_u16(),
        response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok()),
    );
    if !response.status().is_success() {
        let status = response.status();
        // Cache the status immediately: a stalled error body must not discard
        // a received 429 when an outer timeout cancels the request.
        let message = format!("Usage API error ({})", status);
        return cache_anthropic_usage_failure_with_hint(
            cache_key,
            message,
            response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
        );
    }

    let data: UsageResponse = match response.json().await {
        Ok(data) => data,
        Err(error) => {
            return cache_anthropic_usage_failure(
                cache_key,
                format!("Failed to parse usage response: {error}"),
            );
        }
    };

    let quota_known = data
        .five_hour
        .as_ref()
        .and_then(|window| window.utilization)
        .is_some()
        && data
            .seven_day
            .as_ref()
            .and_then(|window| window.utilization)
            .is_some();
    let reset_status = serde_json::json!({ "juniper_tide": data.juniper_tide });
    let usage = UsageData {
        five_hour: data
            .five_hour
            .as_ref()
            .and_then(|w| w.utilization)
            .map(usage_percent_to_ratio)
            .unwrap_or(0.0),
        five_hour_resets_at: data.five_hour.as_ref().and_then(|w| w.resets_at.clone()),
        seven_day: data
            .seven_day
            .as_ref()
            .and_then(|w| w.utilization)
            .map(usage_percent_to_ratio)
            .unwrap_or(0.0),
        seven_day_resets_at: data.seven_day.as_ref().and_then(|w| w.resets_at.clone()),
        seven_day_opus: data
            .seven_day_opus
            .as_ref()
            .and_then(|w| w.utilization)
            .map(usage_percent_to_ratio),
        model_scoped: data
            .limits
            .into_iter()
            .filter(|limit| limit.kind.as_deref() == Some("weekly_scoped"))
            .filter_map(|limit| {
                let model_name = limit.scope?.model?.display_name?;
                Some(ModelScopedUsageWindow {
                    model_name,
                    utilization: usage_percent_to_ratio(limit.percent?),
                    resets_at: limit.resets_at,
                })
            })
            .collect(),
        extra_usage_enabled: data
            .extra_usage
            .as_ref()
            .and_then(|e| e.is_enabled)
            .unwrap_or(false),
        fetched_at: Some(Instant::now()),
        last_success_at: Some(Instant::now()),
        refresh_after: None,
        last_error: None,
    };

    if quota_known
        && !usage.is_stale()
        && [usage.five_hour, usage.seven_day]
            .into_iter()
            .chain(usage.seven_day_opus)
            .chain(usage.model_scoped.iter().map(|window| window.utilization))
            .all(|ratio| ratio.is_finite() && (0.0..0.99).contains(&ratio))
    {
        match auth::claude::list_accounts() {
            Ok(accounts) => {
                for account in accounts
                    .iter()
                    .filter(|account| account.access == access_token)
                {
                    crate::provider::models::clear_quota_unavailability_after_probe(
                        "claude",
                        &account.label,
                        probe_started,
                    );
                }
            }
            Err(error) => {
                crate::logging::debug(&format!("Cannot attribute Claude quota recovery: {error}"))
            }
        }
    }
    let usage = disk_cache::store_success_with_reset_status(&cache_key, &usage, Some(reset_status));
    store_anthropic_usage(cache_key, usage.clone());
    Ok(usage)
}

/// A failed request keeps any last-known limits, but marks them as stale and
/// shares the error timestamp for cross-process endpoint backoff.
fn cache_anthropic_usage_failure(cache_key: String, message: String) -> Result<UsageData> {
    cache_anthropic_usage_failure_with_hint(cache_key, message, None)
}

fn cache_anthropic_usage_failure_with_hint(
    cache_key: String,
    message: String,
    retry_after: Option<&str>,
) -> Result<UsageData> {
    let data = disk_cache::store_error_with_hint(&cache_key, &message, retry_after);
    let has_good = data.last_success_at.is_some();
    store_anthropic_usage(cache_key, data.clone());
    if has_good {
        Ok(data)
    } else {
        Err(anyhow::anyhow!(message))
    }
}

/// Fetch subscription limits and API-key activity. Remote probes are cached
/// to avoid hitting rate limits, but local spend and recency are always live.
pub async fn fetch_all_provider_usage() -> Vec<ProviderUsage> {
    fetch_all_provider_usage_progressive(|_| {}).await
}

/// Fetch usage from all connected providers and report incremental progress as
/// each provider/account finishes. Cached data is emitted immediately when
/// available so the UI can show useful stale/fresh context while live refreshes
/// are still in flight.
pub async fn fetch_all_provider_usage_progressive<F>(mut on_update: F) -> Vec<ProviderUsage>
where
    F: FnMut(ProviderUsageProgress) + Send,
{
    let home = provider_cache_home();
    accessors::current_anthropic_usage_key();
    let mut anthropic_generation = credential_keys::anthropic_usage_generation();
    let openai_generation = openai_usage_generation();
    let (mut results, all_fresh) = cached_provider_reports(home.as_deref());
    let activity = local_activity::Snapshot::read();
    if !results.is_empty() {
        activity.refresh(&mut results);
    }

    accessors::current_anthropic_usage_key();
    if all_fresh && anthropic_generation == credential_keys::anthropic_usage_generation() {
        on_update(ProviderUsageProgress {
            completed: results.len(),
            total: results.len(),
            done: true,
            from_cache: true,
            results: results.clone(),
        });
        return results;
    }

    if !results.is_empty() {
        on_update(ProviderUsageProgress {
            results: results.clone(),
            completed: 0,
            total: 0,
            done: false,
            from_cache: true,
        });
    }

    let mut tasks = tokio::task::JoinSet::<Option<ProviderUsage>>::new();
    let (mut total, mut anthropic_key) =
        enqueue_with_stable_anthropic_key(|| enqueue_provider_usage_tasks(&mut tasks, &activity));
    // Stale or ledger-only cards are useful while loading but must not become
    // fresh quota reports if their credential disappeared or a probe failed.
    let mut fetched = HashMap::new();

    let mut completed = 0usize;
    for attempt in 0..2 {
        while let Some(joined) = tasks.join_next().await {
            completed += 1;
            accessors::current_anthropic_usage_key();
            let current = anthropic_generation == credential_keys::anthropic_usage_generation();
            if !current {
                results.retain(|report| !is_anthropic_oauth_report(report));
                fetched.retain(|_, report| !is_anthropic_oauth_report(report));
            }
            if let Ok(Some(mut report)) = joined
                && (current || !is_anthropic_oauth_report(&report))
            {
                fetched.insert(report_key(&report).to_owned(), report.clone());
                activity.attach(&mut report);
                upsert_provider_usage(&mut results, report);
            }

            on_update(ProviderUsageProgress {
                results: results.clone(),
                completed,
                total,
                done: false,
                from_cache: false,
            });
        }
        let reports: Vec<_> = fetched.values().cloned().collect();
        sync_cached_usage_from_reports(
            &reports,
            anthropic_key.as_deref(),
            anthropic_generation,
            openai_generation,
        )
        .await;
        accessors::current_anthropic_usage_key();
        let current = credential_keys::anthropic_usage_generation();
        if anthropic_generation == current {
            break;
        }
        results.retain(|report| !is_anthropic_oauth_report(report));
        fetched.retain(|_, report| !is_anthropic_oauth_report(report));
        if attempt == 1 {
            let report = ProviderUsage {
                provider_name: "Anthropic".into(),
                error: Some(
                    "Claude credentials changed again while fetching usage; retry /usage.".into(),
                ),
                ..Default::default()
            };
            fetched.insert(report_key(&report).to_owned(), report);
            break;
        }
        // A verified rotation changes token identity too; retry only Claude, once.
        anthropic_generation = current;
        let (added, key) =
            enqueue_with_stable_anthropic_key(|| enqueue_anthropic_usage_tasks(&mut tasks));
        total += added;
        anthropic_key = key;
    }

    let reports: Vec<_> = fetched.into_values().collect();
    let mut results = reports.clone();

    if let Some(home) = home
        && provider_cache_home().as_ref() == Some(&home)
        && let Ok(mut cache) = PROVIDER_USAGE_CACHE.lock()
        && openai_generation == openai_usage_generation()
        && anthropic_generation == credential_keys::anthropic_usage_generation()
    {
        *cache = Some(ProviderUsageCache {
            home,
            fetched_at: Instant::now(),
            reports,
        });
    }
    // A completion can arrive while the remote probes are still outstanding.
    local_activity::Snapshot::read().refresh(&mut results);

    on_update(ProviderUsageProgress {
        results: results.clone(),
        completed: total,
        total,
        done: true,
        from_cache: false,
    });

    results
}

fn report_key(report: &ProviderUsage) -> &str {
    report
        .oauth_source_key
        .as_deref()
        .unwrap_or(&report.provider_name)
}

fn upsert_provider_usage(results: &mut Vec<ProviderUsage>, report: ProviderUsage) {
    if let Some(existing) = results
        .iter_mut()
        .find(|existing| report_key(existing) == report_key(&report))
    {
        *existing = report;
    } else {
        results.push(report);
    }
    sort_reports_most_recent_first(results);
}

/// Order reports so the most recently used login comes first. Sources jcode
/// has never used sort last, alphabetically for stability.
fn sort_reports_most_recent_first(results: &mut [ProviderUsage]) {
    results.sort_by(|a, b| {
        b.last_used_unix_secs
            .cmp(&a.last_used_unix_secs)
            .then_with(|| a.provider_name.cmp(&b.provider_name))
            .then_with(|| report_key(a).cmp(report_key(b)))
    });
}

/// The historically named field is the stable activity identity, not an
/// indication that a credential is OAuth. Never infer it from a display name.
fn sourced(mut report: ProviderUsage, source_key: impl Into<String>) -> ProviderUsage {
    report.oauth_source_key = Some(source_key.into());
    report
}

fn enqueue_provider_usage_tasks(
    tasks: &mut tokio::task::JoinSet<Option<ProviderUsage>>,
    activity: &local_activity::Snapshot,
) -> usize {
    let mut total = 0usize;

    total += enqueue_anthropic_usage_tasks(tasks);
    total += enqueue_openai_usage_tasks(tasks);
    total += enqueue_api_key_usage_tasks(tasks, activity);

    if openrouter_api_key().is_some() {
        tasks.spawn(async {
            fetch_openrouter_usage_report()
                .await
                .map(|report| sourced(report, "openrouter"))
        });
        total += 1;
    }

    if auth::copilot::has_copilot_credentials() {
        tasks.spawn(async {
            fetch_copilot_usage_report()
                .await
                .map(|report| sourced(report, "copilot"))
        });
        total += 1;
    }

    total += antigravity::enqueue(tasks);

    if auth::gemini::has_api_key() {
        tasks.spawn(async {
            fetch_gemini_usage_report()
                .await
                .map(|report| sourced(report, "gemini"))
        });
        total += 1;
    }

    if auth::cursor::has_cursor_native_auth() {
        tasks.spawn(async {
            fetch_cursor_usage_report()
                .await
                .map(|report| sourced(report, "cursor"))
        });
        total += 1;
    }

    if crate::subscription_catalog::configured_api_key().is_some() {
        tasks.spawn(async {
            fetch_jcode_usage_report()
                .await
                .map(|report| sourced(report, "jcode"))
        });
        total += 1;
    }

    total
}

/// Avoid generic recency-only cards for sources covered by a dedicated probe.
/// New spend still shows immediately when that provider is not in the cache.
fn activity_source_has_dedicated_report(source_key: &str) -> bool {
    // Dual-auth and OAuth surfaces always reported above.
    if source_key.starts_with("claude:") || source_key.starts_with("openai:") {
        return true;
    }
    match source_key {
        "openrouter" => openrouter_api_key().is_some(),
        "copilot" => auth::copilot::has_copilot_credentials(),
        "antigravity" => auth::antigravity::official_cli_available(),
        "gemini" => auth::gemini::has_api_key(),
        "cursor" => auth::cursor::has_cursor_native_auth(),
        "jcode" => crate::subscription_catalog::configured_api_key().is_some(),
        _ => {
            // The native Muse subscription stores its credential outside the env
            // files, so it needs its own check; without it the subscription is
            // reported twice and the generic entry wins with an empty snapshot.
            if source_key == format!("openai-compatible:{}", crate::auth::muse::PROFILE_ID) {
                return crate::auth::muse::has_cached_auth();
            }
            // Direct OpenAI-compatible profiles are reported by the API-key
            // module whenever their key is configured.
            source_key
                .strip_prefix("openai-compatible:")
                .and_then(crate::provider_catalog::openai_compatible_profile_by_id)
                .map(|profile| {
                    crate::provider_catalog::load_api_key_from_env_or_config(
                        profile.api_key_env,
                        profile.env_file,
                    )
                    .is_some()
                })
                .unwrap_or(false)
        }
    }
}

fn enqueue_anthropic_usage_tasks(tasks: &mut tokio::task::JoinSet<Option<ProviderUsage>>) -> usize {
    let accounts = match auth::claude::list_accounts() {
        Ok(a) if !a.is_empty() => a,
        _ => match auth::claude::load_credentials_with_source() {
            Ok((creds, source)) if !creds.access_token.is_empty() => {
                tasks.spawn(async move {
                    let report = fetch_anthropic_usage_for_token(
                        "Anthropic (Claude)".to_string(),
                        creds.access_token,
                        creds.refresh_token,
                        None,
                        Some(source),
                        creds.expires_at,
                    )
                    .await;
                    Some(sourced(report, "claude:oauth:default"))
                });
                return 1;
            }
            _ => return 0,
        },
    };

    let active_label = auth::claude::active_account_label();
    let account_count = accounts.len();
    for account in accounts {
        let label = if account_count > 1 {
            let active_marker = if active_label.as_deref() == Some(&account.label) {
                " ✦"
            } else {
                ""
            };
            let name = auth::account_store::masked_account_name(account.email.as_deref());
            format!("Anthropic - {name}{active_marker}")
        } else {
            let email_suffix = account
                .email
                .as_deref()
                .map(mask_email)
                .map(|m| format!(" ({})", m))
                .unwrap_or_default();
            format!("Anthropic (Claude){}", email_suffix)
        };

        tasks.spawn(async move {
            let source_key = format!("claude:oauth:{}", account.label);
            let report = fetch_anthropic_usage_for_token(
                label,
                account.access,
                account.refresh,
                Some(account.label),
                None,
                account.expires,
            )
            .await;
            Some(sourced(report, source_key))
        });
    }

    account_count
}

fn enqueue_openai_usage_tasks(tasks: &mut tokio::task::JoinSet<Option<ProviderUsage>>) -> usize {
    let accounts = auth::codex::list_accounts().unwrap_or_default();
    if !accounts.is_empty() {
        let active_label = auth::codex::active_account_label();
        let account_count = accounts.len();
        for account in accounts {
            let display_name = openai_provider_display_name(
                account.email.as_deref(),
                account_count,
                active_label.as_deref() == Some(&account.label),
            );
            let account_label = account.label;
            let creds = auth::codex::CodexCredentials {
                access_token: account.access_token,
                refresh_token: account.refresh_token,
                id_token: account.id_token,
                account_id: account.account_id,
                expires_at: account.expires_at,
            };
            tasks.spawn(async move {
                let source_key = format!("openai:oauth:{}", account_label);
                let report =
                    fetch_openai_usage_for_account(display_name, creds, Some(&account_label)).await;
                Some(sourced(report, source_key))
            });
        }
        return account_count;
    }

    let creds = match auth::codex::load_credentials() {
        Ok(creds) => creds,
        Err(_) => return 0,
    };
    let is_chatgpt = !creds.refresh_token.is_empty() || creds.id_token.is_some();
    if !is_chatgpt || creds.access_token.is_empty() {
        return 0;
    }

    tasks.spawn(async move {
        let report = fetch_openai_usage_for_account(
            openai_provider_display_name(None, 1, true),
            creds,
            None,
        )
        .await;
        Some(sourced(report, "openai:oauth:default"))
    });
    1
}

fn enqueue_with_stable_anthropic_key(enqueue: impl FnOnce() -> usize) -> (usize, Option<String>) {
    let before = accessors::current_anthropic_usage_key();
    let generation = credential_keys::anthropic_usage_generation();
    let total = enqueue();
    let after = accessors::current_anthropic_usage_key();
    let key = before.filter(|key| {
        after.as_ref() == Some(key) && generation == credential_keys::anthropic_usage_generation()
    });
    (total, key)
}

fn is_anthropic_oauth_report(report: &ProviderUsage) -> bool {
    match report.oauth_source_key.as_deref() {
        Some(key) => key.starts_with("claude:oauth:"),
        None => {
            report.provider_name.starts_with("Anthropic (Claude)")
                || report.provider_name.starts_with("Anthropic - ")
        }
    }
}

async fn sync_cached_usage_from_reports(
    results: &[ProviderUsage],
    anthropic_key: Option<&str>,
    anthropic_generation: u64,
    openai_generation: u64,
) {
    sync_active_anthropic_usage_from_reports(anthropic_key, anthropic_generation).await;
    sync_openai_usage_from_reports(results, openai_generation).await;
}

async fn sync_active_anthropic_usage_from_reports(expected_key: Option<&str>, generation: u64) {
    let Some(key) = expected_key else {
        return;
    };
    if accessors::current_anthropic_usage_key().as_deref() != Some(key)
        || generation != credential_keys::anthropic_usage_generation()
    {
        return;
    }
    // Display reports carry no credential proof; only the scoped cache may publish quota.
    let Some(data) = cached_or_shared_anthropic_usage(key) else {
        return;
    };
    let usage = get_usage().await;
    let mut snapshot = usage.write().await;
    if generation != credential_keys::anthropic_usage_generation()
        || !credential_keys::key_is_current(key)
    {
        return;
    }
    *snapshot = accessors::ActiveUsage {
        key: Some(key.to_owned()),
        data,
    };
}

async fn sync_openai_usage_from_reports(results: &[ProviderUsage], generation: u64) {
    let report = active_openai_usage_report(results);
    let usage = get_openai_usage_cell().await;
    let mut cached = usage.write().await;
    if generation != openai_usage_generation() {
        return;
    }

    match report {
        Some(report) => {
            *cached = openai_usage_data_from_provider_report(report);
        }
        None => {
            *cached = OpenAIUsageData {
                fetched_at: Some(Instant::now()),
                last_error: Some("No OpenAI/Codex OAuth credentials found".to_string()),
                ..Default::default()
            };
        }
    }
}

#[cfg(test)]
fn active_anthropic_usage_report(results: &[ProviderUsage]) -> Option<&ProviderUsage> {
    // An API key can be the most recently used Anthropic credential, but it
    // must never replace the active OAuth account's quota or reset state.
    results
        .iter()
        .filter(|report| is_anthropic_oauth_report(report))
        .min_by_key(|report| !report.provider_name.contains(" ✦"))
}
fn active_openai_usage_report(results: &[ProviderUsage]) -> Option<&ProviderUsage> {
    let accounts = auth::codex::list_accounts().unwrap_or_default();
    if accounts.is_empty() {
        return results
            .iter()
            .find(|report| match report.oauth_source_key.as_deref() {
                Some(key) => key == "openai:oauth:default",
                None => report.provider_name.starts_with("OpenAI (ChatGPT)"),
            });
    }

    let active_label = auth::codex::active_account_label();
    let account = active_label
        .as_deref()
        .and_then(|label| accounts.iter().find(|account| account.label == label))
        .or_else(|| accounts.first())?;
    let key = format!("openai:oauth:{}", account.label);
    let expected_name =
        openai_provider_display_name(account.email.as_deref(), accounts.len(), accounts.len() > 1);
    results
        .iter()
        .find(|report| report.oauth_source_key.as_deref() == Some(&key))
        // Direct account probes do not go through the aggregate source tagger.
        .or_else(|| {
            results.iter().find(|report| {
                report.oauth_source_key.is_none() && report.provider_name == expected_name
            })
        })
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "usage/credential_cache_tests.rs"]
mod credential_cache_tests;

#[cfg(test)]
mod anthropic_source_tests;
