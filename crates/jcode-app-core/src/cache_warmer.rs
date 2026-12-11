//! Daemon-owned active Anthropic prompt-cache warmer.
//!
//! Keeps hot Anthropic prompt caches alive across long tool waits (`streaming` phase)
//! and idle gaps between turns (`idle` phase) using zero-output (`max_tokens: 0`)
//! refreshes. Designed from observed real-world telemetry:
//! - Only warms Anthropic first-party/OAuth sessions with reusable prompt tokens >= floor.
//! - Uses ski-rental economics: stops before cumulative warm spend reaches the cold-write
//!   cost it is trying to avoid (with a minimum expected savings floor).
//! - Caps swarm/child workers (`parent_id.is_some()`) to `streaming` only so finished
//!   workers never waste tokens warming while idle.
//! - Guards against account/model/prefix drift: any warm with unexpected high `cache_write`
//!   (e.g. >35% of cached tokens) or low `cache_read` immediately stops warming instead of
//!   repeatedly burning cold-write costs.
//! - Supports optional local-time quiet hours (`HH:MM-HH:MM`) for idle warming.
//! - Retries transient errors (408/429/5xx/network) with backoff when >= 90s remain before
//!   cache expiry.
//! - Coordinates with daemon idle shutdown (`has_active_warmers()`), updates daemon
//!   `KvCacheMonitor` baseline on success, and fans out `ServerEvent::KvCacheWarmed` to
//!   attached clients so TUI countdowns reset accurately.

use crate::config::AnthropicCacheWarmingMode;
use crate::message::{Message, ToolDefinition};
use crate::protocol::ServerEvent;
use crate::provider::{PromptCacheWarmOutcome, Provider};
use chrono::Timelike;
use jcode_provider_core::pricing::anthropic_api_pricing_with_tier;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, RwLock};
use tokio::task::JoinHandle;

/// Schedule refresh at 90% of TTL while keeping at least 10s of expiry margin.
const EXPIRY_MARGIN: Duration = Duration::from_secs(10);
/// Backoffs for transient 408/429/5xx/network warm failures.
const TRANSIENT_RETRY_BACKOFFS_SECS: [u64; 3] = [30, 60, 90];
/// Minimum remaining cache TTL required to retry a transient failure.
const TRANSIENT_RETRY_MIN_REMAINING: Duration = Duration::from_secs(90);
/// Fixed continuation probability used for idle expected-savings check.
const IDLE_CONTINUATION_PROBABILITY: f64 = 0.25;
/// Stop warming if a single refresh reports cache_write exceeding this fraction of expected
/// cached tokens (protects against upstream eviction or account-rotation write storms).
const UNEXPECTED_WRITE_STOP_RATIO: f64 = 0.25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarmPhase {
    Streaming,
    Idle,
}

impl WarmPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Streaming => "streaming",
            Self::Idle => "idle",
        }
    }
}

/// Snapshot of the exact wire inputs sent on the most recent Anthropic request.
#[derive(Clone)]
pub struct WarmSnapshot {
    pub session_id: String,
    pub provider: Arc<dyn Provider>,
    pub provider_name: String,
    pub model: String,
    pub service_tier: Option<String>,
    pub account_label: Option<String>,
    pub is_child_worker: bool,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDefinition>,
    pub system_static: String,
    pub system_dynamic: String,
    pub ttl: Duration,
    pub cached_tokens: u64,
    pub last_activity_at: Instant,
    pub phase: WarmPhase,
}

#[derive(Debug, Clone)]
pub struct SessionWarmStatus {
    pub active: bool,
    pub phase: WarmPhase,
    pub model: String,
    pub cached_tokens: u64,
    pub ttl_secs: u64,
    pub warm_count: u32,
    pub total_warm_cost_usd: f64,
    pub next_warm_in_secs: Option<u64>,
    pub last_warm_age_secs: Option<u64>,
    pub last_outcome: String,
    pub stop_reason: Option<String>,
}

/// Runtime hooks supplied by the server so the warmer can update the session's
/// `KvCacheMonitor` and fan out `ServerEvent::KvCacheWarmed` to attached clients.
pub type WarmBroadcastCallback = Arc<dyn Fn(String, u64, ServerEvent) + Send + Sync + 'static>;

#[derive(Debug, Clone, Copy)]
struct PricingRates {
    /// USD per 1M base input tokens.
    input_per_mtok: f64,
    /// USD per 1M cache read tokens.
    cache_read_per_mtok: f64,
    /// USD per 1M cache write tokens for this TTL tier (2x for 1h, 1.25x for 5m).
    cache_write_per_mtok: f64,
}

fn pricing_for_warm(model: &str, service_tier: Option<&str>, ttl: Duration) -> PricingRates {
    let estimate = anthropic_api_pricing_with_tier(model, service_tier);
    let (input_per_mtok, cache_read_per_mtok) = match estimate {
        Some(est) => {
            let inp = est
                .input_price_per_mtok_micros
                .map(|m| m as f64 / 1_000_000.0)
                .unwrap_or(5.0);
            let read = est
                .cache_read_price_per_mtok_micros
                .map(|m| m as f64 / 1_000_000.0)
                .unwrap_or(inp * 0.1);
            (inp, read)
        }
        None => (5.0, 0.5),
    };
    let write_multiplier = if ttl >= Duration::from_secs(3600) {
        2.0
    } else {
        1.25
    };
    PricingRates {
        input_per_mtok,
        cache_read_per_mtok,
        cache_write_per_mtok: input_per_mtok * write_multiplier,
    }
}

/// Estimate the extra cost paid if the cache goes cold and the next turn must rewrite it
/// instead of reading from cache.
pub(crate) fn avoided_cold_rewrite_cost_usd(
    cached_tokens: u64,
    model: &str,
    service_tier: Option<&str>,
    ttl: Duration,
) -> f64 {
    let rates = pricing_for_warm(model, service_tier, ttl);
    let delta_per_mtok = (rates.cache_write_per_mtok - rates.cache_read_per_mtok).max(0.0);
    (cached_tokens as f64 / 1_000_000.0) * delta_per_mtok
}

/// Estimate the cost of one zero-output cache-warm ping (`max_tokens: 0`).
pub(crate) fn estimated_warm_cost_usd(
    cached_tokens: u64,
    model: &str,
    service_tier: Option<&str>,
    ttl: Duration,
) -> f64 {
    let rates = pricing_for_warm(model, service_tier, ttl);
    (cached_tokens as f64 / 1_000_000.0) * rates.cache_read_per_mtok
}

/// Actual dollar cost of a completed warm request from reported usage.
pub(crate) fn actual_warm_cost_usd(
    input_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    model: &str,
    service_tier: Option<&str>,
    ttl: Duration,
) -> f64 {
    let rates = pricing_for_warm(model, service_tier, ttl);
    (input_tokens as f64 / 1_000_000.0) * rates.input_per_mtok
        + (cache_read_tokens as f64 / 1_000_000.0) * rates.cache_read_per_mtok
        + (cache_write_tokens as f64 / 1_000_000.0) * rates.cache_write_per_mtok
}

/// Delay before sending a warm request: 90% of TTL, keeping at least 10 seconds before expiry.
pub(crate) fn warm_delay_for_ttl(ttl: Duration) -> Option<Duration> {
    if ttl <= EXPIRY_MARGIN {
        return None;
    }
    let ninety_pct = Duration::from_secs_f64(ttl.as_secs_f64() * 0.9);
    let capped = ninety_pct.min(ttl.saturating_sub(EXPIRY_MARGIN));
    Some(capped.max(Duration::from_secs(1)))
}

/// Parse `"HH:MM-HH:MM"` quiet hours into `(start_minute_of_day, end_minute_of_day)`.
pub(crate) fn parse_quiet_hours(spec: &str) -> Option<(u16, u16)> {
    let (start_s, end_s) = spec.trim().split_once('-')?;
    let parse_hm = |s: &str| -> Option<u16> {
        let (h_s, m_s) = s.trim().split_once(':')?;
        let Ok(h) = h_s.trim().parse::<u16>() else {
            return None;
        };
        let Ok(m) = m_s.trim().parse::<u16>() else {
            return None;
        };
        (h < 24 && m < 60).then_some(h * 60 + m)
    };
    Some((parse_hm(start_s)?, parse_hm(end_s)?))
}

/// Whether `minute_of_day` (`0..1440`) falls inside `[start, end)` (supports midnight wrap).
pub(crate) fn minute_in_quiet_hours(minute_of_day: u16, start: u16, end: u16) -> bool {
    if start == end {
        return false;
    }
    if start < end {
        minute_of_day >= start && minute_of_day < end
    } else {
        minute_of_day >= start || minute_of_day < end
    }
}

fn currently_in_quiet_hours(spec: Option<&str>) -> bool {
    let Some(spec) = spec.filter(|s| !s.trim().is_empty()) else {
        return false;
    };
    let Some((start, end)) = parse_quiet_hours(spec) else {
        return false;
    };
    let now = chrono::Local::now();
    let minute = (now.hour() as u16) * 60 + (now.minute() as u16);
    minute_in_quiet_hours(minute, start, end)
}

#[derive(Debug, Clone)]
pub(crate) struct WarmPolicyConfig {
    pub mode: AnthropicCacheWarmingMode,
    pub idle_max_age: Duration,
    pub min_tokens: u64,
    pub min_savings_usd: f64,
    pub quiet_hours: Option<String>,
}

impl WarmPolicyConfig {
    fn from_global_config() -> Self {
        let cfg = &crate::config::config().provider;
        Self {
            mode: cfg.anthropic_cache_warming_mode,
            idle_max_age: Duration::from_secs(
                cfg.anthropic_cache_warming_idle_max_minutes
                    .saturating_mul(60),
            ),
            min_tokens: cfg.anthropic_cache_warming_min_tokens,
            min_savings_usd: cfg.anthropic_cache_warming_min_savings_usd.max(0.0),
            quiet_hours: cfg.anthropic_cache_warming_quiet_hours.clone(),
        }
    }
}

/// Decision for whether the next scheduled warm should proceed or stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WarmDecision {
    Proceed,
    Stop(String),
}

pub(crate) fn evaluate_warm_decision(
    snapshot: &WarmSnapshot,
    policy: &WarmPolicyConfig,
    cumulative_warm_cost_usd: f64,
    idle_started_at: Option<Instant>,
    now: Instant,
    in_quiet_hours: bool,
) -> WarmDecision {
    let effective_mode = if snapshot.is_child_worker {
        match policy.mode {
            AnthropicCacheWarmingMode::Off => AnthropicCacheWarmingMode::Off,
            AnthropicCacheWarmingMode::Streaming | AnthropicCacheWarmingMode::Idle => {
                AnthropicCacheWarmingMode::Streaming
            }
        }
    } else {
        policy.mode
    };

    if effective_mode == AnthropicCacheWarmingMode::Off {
        return WarmDecision::Stop("warming disabled by config".to_string());
    }
    if snapshot.phase == WarmPhase::Idle && effective_mode != AnthropicCacheWarmingMode::Idle {
        return WarmDecision::Stop(if snapshot.is_child_worker {
            "swarm worker finished (streaming-only policy)".to_string()
        } else {
            "idle warming disabled (mode=streaming)".to_string()
        });
    }
    if snapshot.cached_tokens < policy.min_tokens {
        return WarmDecision::Stop(format!(
            "cached prompt ({}) below minimum threshold ({})",
            snapshot.cached_tokens, policy.min_tokens
        ));
    }
    if snapshot.phase == WarmPhase::Idle {
        if policy.idle_max_age.is_zero() {
            return WarmDecision::Stop("idle max age is 0".to_string());
        }
        if in_quiet_hours {
            return WarmDecision::Stop("local quiet hours active".to_string());
        }
        let idle_origin = idle_started_at.unwrap_or(snapshot.last_activity_at);
        if now.saturating_duration_since(idle_origin) >= policy.idle_max_age {
            return WarmDecision::Stop(format!(
                "idle warming window ({}m) elapsed",
                policy.idle_max_age.as_secs() / 60
            ));
        }
    }

    let warm_cost = estimated_warm_cost_usd(
        snapshot.cached_tokens,
        &snapshot.model,
        snapshot.service_tier.as_deref(),
        snapshot.ttl,
    );
    let avoided_cost = avoided_cold_rewrite_cost_usd(
        snapshot.cached_tokens,
        &snapshot.model,
        snapshot.service_tier.as_deref(),
        snapshot.ttl,
    );

    // Ski-rental cap: cumulative rent + next rent must never exceed the buyout (cold write).
    if cumulative_warm_cost_usd + warm_cost >= avoided_cost {
        return WarmDecision::Stop(format!(
            "ski-rental cap reached (spent=${cumulative_warm_cost_usd:.3} + next=${warm_cost:.3} >= cold_write=${avoided_cost:.3})"
        ));
    }

    let continuation_prob = match snapshot.phase {
        WarmPhase::Streaming => 1.0,
        WarmPhase::Idle => IDLE_CONTINUATION_PROBABILITY,
    };
    let expected_savings = avoided_cost * continuation_prob - warm_cost;
    if expected_savings < policy.min_savings_usd {
        return WarmDecision::Stop(format!(
            "expected savings (${expected_savings:.3}) below floor (${:.3})",
            policy.min_savings_usd
        ));
    }

    WarmDecision::Proceed
}

struct SessionEntry {
    generation: u64,
    snapshot: WarmSnapshot,
    idle_started_at: Option<Instant>,
    cache_expires_at: Instant,
    next_warm_at: Option<Instant>,
    last_warm_at: Option<Instant>,
    warm_count: u32,
    total_warm_cost_usd: f64,
    last_outcome: String,
    stop_reason: Option<String>,
    active: bool,
    notify: Arc<Notify>,
    task: Option<JoinHandle<()>>,
}

struct Registry {
    entries: HashMap<String, SessionEntry>,
    next_generation: u64,
    broadcast: Option<WarmBroadcastCallback>,
}

impl Registry {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            next_generation: 1,
            broadcast: None,
        }
    }
}

static REGISTRY: LazyLock<StdMutex<Registry>> = LazyLock::new(|| StdMutex::new(Registry::new()));

/// Install server-level callback used to refresh daemon `KvCacheMonitor` and fan out
/// `ServerEvent::KvCacheWarmed` to attached clients.
pub fn install_broadcast_callback(callback: WarmBroadcastCallback) {
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    reg.broadcast = Some(callback);
}

/// Returns true when at least one session has an active cache-warmer timer running.
/// Used by daemon idle shutdown so detaching the last TUI does not kill active warming.
pub fn has_active_warmers() -> bool {
    let reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    reg.entries.values().any(|entry| entry.active)
}

/// Inspect the current warmer status for a session (for `/cache` and diagnostics).
pub fn session_status(session_id: &str) -> Option<SessionWarmStatus> {
    let reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let entry = reg.entries.get(session_id)?;
    let now = Instant::now();
    Some(SessionWarmStatus {
        active: entry.active,
        phase: entry.snapshot.phase,
        model: entry.snapshot.model.clone(),
        cached_tokens: entry.snapshot.cached_tokens,
        ttl_secs: entry.snapshot.ttl.as_secs(),
        warm_count: entry.warm_count,
        total_warm_cost_usd: entry.total_warm_cost_usd,
        next_warm_in_secs: entry
            .active
            .then_some(entry.next_warm_at)
            .flatten()
            .map(|t| t.saturating_duration_since(now).as_secs()),
        last_warm_age_secs: entry
            .last_warm_at
            .map(|t| now.saturating_duration_since(t).as_secs()),
        last_outcome: entry.last_outcome.clone(),
        stop_reason: entry.stop_reason.clone(),
    })
}

/// Record a newly completed Anthropic request and arm/update the session's cache warmer.
///
/// Only arms for Anthropic (`claude`) sessions with a valid TTL and cached tokens above
/// the configured minimum floor. Non-Anthropic providers automatically stop any prior
/// warmer for this session.
pub fn record_request_completed(snapshot: WarmSnapshot) {
    let is_anthropic = snapshot.provider_name.eq_ignore_ascii_case("claude")
        || snapshot.provider_name.eq_ignore_ascii_case("anthropic");
    if !is_anthropic {
        stop_session(
            &snapshot.session_id,
            "provider switched away from Anthropic",
        );
        return;
    }

    let policy = WarmPolicyConfig::from_global_config();
    if policy.mode == AnthropicCacheWarmingMode::Off {
        stop_session(&snapshot.session_id, "warming disabled by config");
        return;
    }

    let Some(delay) = warm_delay_for_ttl(snapshot.ttl) else {
        stop_session(&snapshot.session_id, "cache TTL too short to warm");
        return;
    };

    let now = Instant::now();
    let decision = evaluate_warm_decision(
        &snapshot,
        &policy,
        0.0,
        (snapshot.phase == WarmPhase::Idle).then_some(now),
        now,
        currently_in_quiet_hours(policy.quiet_hours.as_deref()),
    );

    let session_id = snapshot.session_id.clone();
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(prev) = reg.entries.remove(&session_id) {
        if let Some(handle) = prev.task {
            handle.abort();
        }
    }

    if let WarmDecision::Stop(reason) = decision {
        reg.entries.insert(
            session_id,
            SessionEntry {
                generation: 0,
                snapshot,
                idle_started_at: None,
                cache_expires_at: now,
                next_warm_at: None,
                last_warm_at: None,
                warm_count: 0,
                total_warm_cost_usd: 0.0,
                last_outcome: "skipped".to_string(),
                stop_reason: Some(reason),
                active: false,
                notify: Arc::new(Notify::new()),
                task: None,
            },
        );
        return;
    }

    let generation = reg.next_generation;
    reg.next_generation = reg.next_generation.wrapping_add(1).max(1);
    let notify = Arc::new(Notify::new());
    let next_warm_at = now + delay;
    let cache_expires_at = now + snapshot.ttl;
    let idle_started_at = (snapshot.phase == WarmPhase::Idle).then_some(now);

    let task = spawn_warmer_task(session_id.clone(), generation, Arc::clone(&notify));
    reg.entries.insert(
        session_id.clone(),
        SessionEntry {
            generation,
            snapshot,
            idle_started_at,
            cache_expires_at,
            next_warm_at: Some(next_warm_at),
            last_warm_at: None,
            warm_count: 0,
            total_warm_cost_usd: 0.0,
            last_outcome: "armed".to_string(),
            stop_reason: None,
            active: true,
            notify,
            task: Some(task),
        },
    );
}

/// Transition an armed session from `Streaming` to `Idle` when its turn settles.
/// If the session is a child worker or idle warming is disabled, stops immediately.
pub fn transition_to_idle(session_id: &str) {
    let policy = WarmPolicyConfig::from_global_config();
    let now = Instant::now();
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let Some(entry) = reg.entries.get_mut(session_id) else {
        return;
    };
    if !entry.active {
        return;
    }
    entry.snapshot.phase = WarmPhase::Idle;
    entry.idle_started_at.get_or_insert(now);

    if let WarmDecision::Stop(reason) = evaluate_warm_decision(
        &entry.snapshot,
        &policy,
        entry.total_warm_cost_usd,
        entry.idle_started_at,
        now,
        currently_in_quiet_hours(policy.quiet_hours.as_deref()),
    ) {
        entry.active = false;
        entry.next_warm_at = None;
        entry.stop_reason = Some(reason.clone());
        entry.last_outcome = "stopped".to_string();
        if let Some(handle) = entry.task.take() {
            handle.abort();
        }
        crate::logging::info(&format!(
            "CacheWarmer stopped on idle transition session={session_id}: {reason}"
        ));
    } else {
        entry.notify.notify_one();
    }
}

/// Pause warming while a real provider request is starting for this session, so a
/// background warm never races a foreground completion.
pub fn pause_for_foreground_request(session_id: &str) {
    stop_session(session_id, "foreground request started");
}

/// Stop warming for a session (compaction, rewind, clear, model switch, close).
pub fn stop_session(session_id: &str, reason: &str) {
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = reg.entries.get_mut(session_id) {
        let was_active = entry.active;
        entry.active = false;
        entry.next_warm_at = None;
        entry.stop_reason = Some(reason.to_string());
        if let Some(handle) = entry.task.take() {
            handle.abort();
        }
        if was_active {
            crate::logging::debug(&format!(
                "CacheWarmer stopped session={session_id}: {reason}"
            ));
        }
    }
}

/// Remove a closed session completely from the warmer registry to avoid memory retention.
pub fn remove_session(session_id: &str) {
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(mut entry) = reg.entries.remove(session_id) {
        if let Some(handle) = entry.task.take() {
            handle.abort();
        }
    }
}

fn spawn_warmer_task(session_id: String, generation: u64, notify: Arc<Notify>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut transient_retry_index: usize = 0;

        loop {
            let sleep_until = {
                let reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
                let Some(entry) = reg.entries.get(&session_id) else {
                    return;
                };
                if !entry.active || entry.generation != generation {
                    return;
                }
                entry.next_warm_at
            };

            let Some(deadline) = sleep_until else {
                return;
            };

            let wait = deadline.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = notify.notified() => {
                        continue;
                    }
                }
            }

            // Re-check policy, generation, and account binding right before sending.
            let (snapshot, policy, spent_so_far, idle_started_at, cache_expires_at) = {
                let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
                let Some(entry) = reg.entries.get_mut(&session_id) else {
                    return;
                };
                if !entry.active || entry.generation != generation {
                    return;
                }

                // Abort if the provider's model or OAuth account drifted since snapshot capture.
                let live_model = entry.snapshot.provider.model();
                let live_account = entry.snapshot.provider.serving_oauth_account_label();
                if live_model != entry.snapshot.model
                    || (entry.snapshot.account_label.is_some()
                        && live_account.is_some()
                        && live_account != entry.snapshot.account_label)
                {
                    let reason = format!(
                        "route drifted (model {}->{}, account {:?}->{:?})",
                        entry.snapshot.model,
                        live_model,
                        entry.snapshot.account_label,
                        live_account
                    );
                    entry.active = false;
                    entry.next_warm_at = None;
                    entry.stop_reason = Some(reason.clone());
                    entry.last_outcome = "stopped".to_string();
                    crate::logging::info(&format!(
                        "CacheWarmer stopped session={session_id}: {reason}"
                    ));
                    return;
                }

                let policy = WarmPolicyConfig::from_global_config();
                let now = Instant::now();
                if let WarmDecision::Stop(reason) = evaluate_warm_decision(
                    &entry.snapshot,
                    &policy,
                    entry.total_warm_cost_usd,
                    entry.idle_started_at,
                    now,
                    currently_in_quiet_hours(policy.quiet_hours.as_deref()),
                ) {
                    entry.active = false;
                    entry.next_warm_at = None;
                    entry.stop_reason = Some(reason.clone());
                    entry.last_outcome = "stopped".to_string();
                    crate::logging::info(&format!(
                        "CacheWarmer stopped session={session_id}: {reason}"
                    ));
                    return;
                }

                (
                    entry.snapshot.clone(),
                    policy,
                    entry.total_warm_cost_usd,
                    entry.idle_started_at,
                    entry.cache_expires_at,
                )
            };

            let outcome = snapshot
                .provider
                .warm_prompt_cache(
                    &snapshot.messages,
                    &snapshot.tools,
                    &snapshot.system_static,
                    &snapshot.system_dynamic,
                )
                .await;

            let now = Instant::now();
            let mut broadcast_event: Option<(WarmBroadcastCallback, u64, ServerEvent)> = None;

            {
                let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
                let broadcast_cb = reg.broadcast.clone();
                let Some(entry) = reg.entries.get_mut(&session_id) else {
                    return;
                };
                if !entry.active || entry.generation != generation {
                    return;
                }

                match outcome {
                    PromptCacheWarmOutcome::Warmed(usage) => {
                        transient_retry_index = 0;
                        let warm_cost = actual_warm_cost_usd(
                            usage.input_tokens,
                            usage.cache_read_input_tokens,
                            usage.cache_creation_input_tokens,
                            &usage.model,
                            usage.service_tier.as_deref(),
                            entry.snapshot.ttl,
                        );
                        entry.warm_count = entry.warm_count.saturating_add(1);
                        entry.total_warm_cost_usd += warm_cost;
                        entry.last_warm_at = Some(now);

                        // Adopt observed TTL tier if provider wrote a specific tier.
                        if usage.cache_creation_1h_tokens.unwrap_or(0) > 0 {
                            entry.snapshot.ttl = Duration::from_secs(3600);
                        } else if usage.cache_creation_5m_tokens.unwrap_or(0) > 0 {
                            entry.snapshot.ttl = Duration::from_secs(300);
                        }

                        // Detect unexpected cache miss/eviction during warm!
                        // If a warm had to cold-write >25% of expected tokens or read almost nothing,
                        // STOP warming immediately instead of burning cold-write costs again.
                        let write_ratio = if entry.snapshot.cached_tokens > 0 {
                            usage.cache_creation_input_tokens as f64
                                / entry.snapshot.cached_tokens as f64
                        } else {
                            0.0
                        };
                        let read_miss = usage.cache_read_input_tokens == 0
                            && entry.snapshot.cached_tokens >= policy.min_tokens;

                        crate::logging::info(&format!(
                            "CacheWarmer warm #{} session={} phase={} model={} read={} write={} in={} out={} cost=${:.4} total=${:.4}",
                            entry.warm_count,
                            session_id,
                            entry.snapshot.phase.as_str(),
                            usage.model,
                            usage.cache_read_input_tokens,
                            usage.cache_creation_input_tokens,
                            usage.input_tokens,
                            usage.output_tokens,
                            warm_cost,
                            entry.total_warm_cost_usd,
                        ));

                        if let Some(cb) = broadcast_cb {
                            let event = ServerEvent::KvCacheWarmed {
                                cache_read_tokens: usage.cache_read_input_tokens,
                                cache_creation_tokens: usage.cache_creation_input_tokens,
                                ttl_secs: entry.snapshot.ttl.as_secs(),
                                warm_count: entry.warm_count,
                                total_warm_cost_usd: entry.total_warm_cost_usd,
                                phase: entry.snapshot.phase.as_str().to_string(),
                            };
                            broadcast_event = Some((cb, usage.cache_read_input_tokens, event));
                        }

                        if read_miss || write_ratio > UNEXPECTED_WRITE_STOP_RATIO {
                            let reason = format!(
                                "warm observed cache miss/eviction (read={}, write={})",
                                usage.cache_read_input_tokens, usage.cache_creation_input_tokens
                            );
                            entry.active = false;
                            entry.next_warm_at = None;
                            entry.last_outcome = "miss".to_string();
                            entry.stop_reason = Some(reason.clone());
                            crate::logging::warn(&format!(
                                "CacheWarmer stopping session={session_id}: {reason}"
                            ));
                        } else {
                            // Refresh TTL window and schedule next warm if economics still allow.
                            entry.cache_expires_at = now + entry.snapshot.ttl;
                            entry.last_outcome = "hit".to_string();
                            if usage.cache_read_input_tokens > 0 {
                                entry.snapshot.cached_tokens = usage.cache_read_input_tokens;
                            }
                            let next_decision = evaluate_warm_decision(
                                &entry.snapshot,
                                &policy,
                                spent_so_far + warm_cost,
                                idle_started_at,
                                now,
                                currently_in_quiet_hours(policy.quiet_hours.as_deref()),
                            );
                            match (next_decision, warm_delay_for_ttl(entry.snapshot.ttl)) {
                                (WarmDecision::Proceed, Some(delay)) => {
                                    entry.next_warm_at = Some(now + delay);
                                }
                                (WarmDecision::Stop(reason), _) => {
                                    entry.active = false;
                                    entry.next_warm_at = None;
                                    entry.stop_reason = Some(reason.clone());
                                    crate::logging::info(&format!(
                                        "CacheWarmer finished after warm #{} session={session_id}: {reason}",
                                        entry.warm_count
                                    ));
                                }
                                (_, None) => {
                                    entry.active = false;
                                    entry.next_warm_at = None;
                                    entry.stop_reason = Some("TTL too short".to_string());
                                }
                            }
                        }
                    }
                    PromptCacheWarmOutcome::RetryableError { status, message } => {
                        let remaining = cache_expires_at.saturating_duration_since(now);
                        if transient_retry_index < TRANSIENT_RETRY_BACKOFFS_SECS.len()
                            && remaining >= TRANSIENT_RETRY_MIN_REMAINING
                        {
                            let backoff = Duration::from_secs(
                                TRANSIENT_RETRY_BACKOFFS_SECS[transient_retry_index],
                            );
                            transient_retry_index += 1;
                            let safe_backoff = backoff
                                .min(remaining.saturating_sub(EXPIRY_MARGIN))
                                .max(Duration::from_secs(5));
                            entry.next_warm_at = Some(now + safe_backoff);
                            entry.last_outcome = format!("retryable_error({status:?})");
                            crate::logging::warn(&format!(
                                "CacheWarmer transient failure session={session_id} (retrying in {}s, {}s left): {message}",
                                safe_backoff.as_secs(),
                                remaining.as_secs()
                            ));
                        } else {
                            entry.active = false;
                            entry.next_warm_at = None;
                            entry.last_outcome = format!("error({status:?})");
                            entry.stop_reason = Some(message.clone());
                            crate::logging::warn(&format!(
                                "CacheWarmer stopped after transient failure session={session_id}: {message}"
                            ));
                        }
                    }
                    PromptCacheWarmOutcome::Unsupported(reason) => {
                        entry.active = false;
                        entry.next_warm_at = None;
                        entry.last_outcome = "unsupported".to_string();
                        entry.stop_reason = Some(reason.to_string());
                        crate::logging::info(&format!(
                            "CacheWarmer unsupported session={session_id}: {reason}"
                        ));
                    }
                    PromptCacheWarmOutcome::FatalError { status, message } => {
                        entry.active = false;
                        entry.next_warm_at = None;
                        entry.last_outcome = format!("fatal_error({status:?})");
                        entry.stop_reason = Some(message.clone());
                        crate::logging::warn(&format!(
                            "CacheWarmer stopped on fatal error session={session_id}: {message}"
                        ));
                    }
                }
            }

            if let Some((cb, cache_read, event)) = broadcast_event {
                cb(session_id.clone(), cache_read, event);
            }
        }
    })
}

/// Helper used by `Server` to wire daemon `SessionAgents` + `SwarmMember` fanout
/// into `cache_warmer::install_broadcast_callback`.
pub(crate) fn install_server_hooks(
    sessions: crate::server::SessionAgents,
    swarm_members: Arc<RwLock<HashMap<String, crate::server::SwarmMember>>>,
) {
    install_broadcast_callback(Arc::new(move |session_id, cache_read_tokens, event| {
        let sessions = Arc::clone(&sessions);
        let swarm_members = Arc::clone(&swarm_members);
        tokio::spawn(async move {
            if let Some(agent_arc) = sessions.get_agent(&session_id).await {
                if let Ok(mut agent) = agent_arc.try_lock() {
                    agent.note_cache_warmed(cache_read_tokens);
                }
            }
            crate::server::fanout_live_client_event(&swarm_members, &session_id, event).await;
        });
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Mutex as AsyncMutex;

    struct MockWarmProvider {
        calls: AtomicUsize,
        outcome: AsyncMutex<PromptCacheWarmOutcome>,
    }

    impl MockWarmProvider {
        fn new(outcome: PromptCacheWarmOutcome) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                outcome: AsyncMutex::new(outcome),
            }
        }
    }

    #[async_trait::async_trait]
    impl Provider for MockWarmProvider {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> anyhow::Result<crate::provider::EventStream> {
            unreachable!()
        }
        async fn warm_prompt_cache(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
            _: &str,
            _: &str,
        ) -> PromptCacheWarmOutcome {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.outcome.lock().await.clone()
        }
        fn name(&self) -> &str {
            "claude"
        }
        fn model(&self) -> String {
            "claude-opus-5-5".to_string()
        }
        fn fork(&self) -> Arc<dyn Provider> {
            unreachable!()
        }
    }

    fn make_snapshot(cached_tokens: u64, phase: WarmPhase, is_child_worker: bool) -> WarmSnapshot {
        WarmSnapshot {
            session_id: "test-session".into(),
            provider: Arc::new(MockWarmProvider::new(PromptCacheWarmOutcome::Unsupported(
                "unused",
            ))),
            provider_name: "claude".into(),
            model: "claude-opus-5-5".into(),
            service_tier: None,
            account_label: Some("claude-fox".into()),
            is_child_worker,
            messages: vec![Message::user("hi")],
            tools: vec![],
            system_static: "sys".into(),
            system_dynamic: String::new(),
            ttl: Duration::from_secs(3600),
            cached_tokens,
            last_activity_at: Instant::now(),
            phase,
        }
    }

    #[test]
    fn delay_uses_ninety_percent_with_ten_second_floor() {
        assert_eq!(
            warm_delay_for_ttl(Duration::from_secs(3600)),
            Some(Duration::from_secs(3240))
        );
        assert_eq!(
            warm_delay_for_ttl(Duration::from_secs(300)),
            Some(Duration::from_secs(270))
        );
        assert_eq!(
            warm_delay_for_ttl(Duration::from_secs(20)),
            Some(Duration::from_secs(10))
        );
        assert_eq!(warm_delay_for_ttl(Duration::from_secs(10)), None);
    }

    #[test]
    fn quiet_hours_handles_normal_and_overnight_windows() {
        assert_eq!(parse_quiet_hours("01:30-08:00"), Some((90, 480)));
        assert!(minute_in_quiet_hours(120, 90, 480));
        assert!(!minute_in_quiet_hours(480, 90, 480));

        assert_eq!(parse_quiet_hours("23:00-07:00"), Some((1380, 420)));
        assert!(minute_in_quiet_hours(1400, 1380, 420));
        assert!(minute_in_quiet_hours(60, 1380, 420));
        assert!(!minute_in_quiet_hours(720, 1380, 420));
    }

    #[test]
    fn policy_enforces_min_tokens_worker_cap_quiet_hours_and_ski_rental() {
        let policy = WarmPolicyConfig {
            mode: AnthropicCacheWarmingMode::Idle,
            idle_max_age: Duration::from_secs(240 * 60),
            min_tokens: 40_000,
            min_savings_usd: 0.05,
            quiet_hours: Some("01:30-08:00".into()),
        };
        let now = Instant::now();

        // 1. Small prompt rejected
        let small = make_snapshot(20_000, WarmPhase::Idle, false);
        assert!(matches!(
            evaluate_warm_decision(&small, &policy, 0.0, Some(now), now, false),
            WarmDecision::Stop(_)
        ));

        // 2. Large Opus 5.5 prompt (200k): avoided=$1.56, warm=$0.04, expected idle savings=$0.35 > $0.05
        let large = make_snapshot(200_000, WarmPhase::Idle, false);
        assert_eq!(
            evaluate_warm_decision(&large, &policy, 0.0, Some(now), now, false),
            WarmDecision::Proceed
        );

        // 3. Quiet hours blocks idle warming, but allows streaming tool waits
        assert!(matches!(
            evaluate_warm_decision(&large, &policy, 0.0, Some(now), now, true),
            WarmDecision::Stop(_)
        ));
        let large_streaming = make_snapshot(200_000, WarmPhase::Streaming, false);
        assert_eq!(
            evaluate_warm_decision(&large_streaming, &policy, 0.0, None, now, true),
            WarmDecision::Proceed
        );

        // 4. Child workers warm while streaming, stop immediately on idle
        let worker_stream = make_snapshot(200_000, WarmPhase::Streaming, true);
        assert_eq!(
            evaluate_warm_decision(&worker_stream, &policy, 0.0, None, now, false),
            WarmDecision::Proceed
        );
        let worker_idle = make_snapshot(200_000, WarmPhase::Idle, true);
        assert!(matches!(
            evaluate_warm_decision(&worker_idle, &policy, 0.0, Some(now), now, false),
            WarmDecision::Stop(_)
        ));

        // 5. Ski-rental cap stops once cumulative spend approaches avoided cold-write cost
        assert!(matches!(
            evaluate_warm_decision(&large, &policy, 1.53, Some(now), now, false),
            WarmDecision::Stop(_)
        ));
    }

    #[tokio::test]
    async fn unexpected_cache_write_stops_warmer_immediately() {
        let provider = Arc::new(MockWarmProvider::new(PromptCacheWarmOutcome::Warmed(
            jcode_provider_core::PromptCacheWarmUsage {
                model: "claude-opus-5-5".into(),
                input_tokens: 2,
                output_tokens: 0,
                cache_read_input_tokens: 18_000,
                cache_creation_input_tokens: 212_000,
                cache_creation_5m_tokens: None,
                cache_creation_1h_tokens: Some(212_000),
                service_tier: None,
                account_label: Some("claude-fox".into()),
            },
        )));
        let sid = format!("test-evict-{}", uuid::Uuid::new_v4());
        let mut snap = make_snapshot(250_000, WarmPhase::Streaming, false);
        snap.session_id = sid.clone();
        snap.provider = provider.clone();
        // Use a tiny TTL just above 10s margin so the timer fires quickly in test (1s).
        snap.ttl = Duration::from_secs(11);

        record_request_completed(snap);
        tokio::time::sleep(Duration::from_millis(1200)).await;

        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        let status = session_status(&sid).expect("status present");
        assert!(!status.active);
        assert_eq!(status.last_outcome, "miss");
        assert!(status.stop_reason.unwrap_or_default().contains("eviction"));
        remove_session(&sid);
    }

    #[tokio::test]
    async fn successful_warm_extends_ttl_reschedules_and_broadcasts_kv_cache_warmed() {
        let provider = Arc::new(MockWarmProvider::new(PromptCacheWarmOutcome::Warmed(
            jcode_provider_core::PromptCacheWarmUsage {
                model: "claude-opus-5-5".into(),
                input_tokens: 2,
                output_tokens: 0,
                cache_read_input_tokens: 200_000,
                cache_creation_input_tokens: 0,
                cache_creation_5m_tokens: Some(0),
                cache_creation_1h_tokens: Some(0),
                service_tier: None,
                account_label: Some("claude-fox".into()),
            },
        )));
        let sid = format!("test-warm-ok-{}", uuid::Uuid::new_v4());
        let events = Arc::new(StdMutex::new(Vec::<(String, u64, ServerEvent)>::new()));
        let events_cb = Arc::clone(&events);
        install_broadcast_callback(Arc::new(move |session_id, cache_read, event| {
            events_cb
                .lock()
                .unwrap()
                .push((session_id, cache_read, event));
        }));

        let mut snap = make_snapshot(200_000, WarmPhase::Streaming, false);
        snap.session_id = sid.clone();
        snap.provider = provider.clone();
        snap.ttl = Duration::from_secs(11); // fires in 1s

        record_request_completed(snap);
        assert!(has_active_warmers());
        transition_to_idle(&sid);
        tokio::time::sleep(Duration::from_millis(1250)).await;

        assert!(provider.calls.load(Ordering::SeqCst) >= 1);
        let status = session_status(&sid).expect("status present");
        assert!(status.active, "warmer should stay armed after a clean warm");
        assert!(status.warm_count >= 1);
        assert_eq!(status.last_outcome, "hit");
        assert!(status.total_warm_cost_usd > 0.0);

        let captured = events.lock().unwrap();
        let matched = captured.iter().find(|(s, _, _)| s == &sid);
        assert!(matched.is_some(), "expected KvCacheWarmed broadcast");
        if let Some((
            _,
            read_tok,
            ServerEvent::KvCacheWarmed {
                cache_read_tokens,
                cache_creation_tokens,
                ttl_secs,
                warm_count,
                phase,
                ..
            },
        )) = matched
        {
            assert_eq!(*read_tok, 200_000);
            assert_eq!(*cache_read_tokens, 200_000);
            assert_eq!(*cache_creation_tokens, 0);
            assert_eq!(*ttl_secs, 11);
            assert_eq!(*warm_count, 1);
            assert_eq!(phase, "idle");
        } else {
            panic!("unexpected broadcast event variant");
        }

        // Foreground pause cancels scheduled warm immediately while preserving last_outcome
        pause_for_foreground_request(&sid);
        let paused = session_status(&sid).expect("paused status present");
        assert!(!paused.active);
        assert!(paused.next_warm_in_secs.is_none());
        assert_eq!(paused.last_outcome, "hit");

        remove_session(&sid);
        assert!(session_status(&sid).is_none());
    }
}
