//! Daemon-side KV (prompt) cache miss detection.
//!
//! The TUI historically detected cache misses on its own by diffing request
//! signatures against a baseline. Other clients (Jcode Desktop, SDK users)
//! never saw those alarms. This monitor runs inside the agent so every client
//! receives the same classified `KvCacheMiss` event.
//!
//! Flow per provider request:
//! 1. [`KvCacheMonitor::begin_request`] with the prompt-shape signature just
//!    before the request is sent.
//! 2. [`KvCacheMonitor::finish_request`] with the provider-reported usage once
//!    the stream completes. Returns a [`KvCacheMiss`] when a meaningful part of
//!    the previously cached prefix was not read back.

use std::time::{Duration, Instant};

/// Misses smaller than this are noise (provider cache block granularity).
pub const MIN_MISSED_TOKENS: u64 = 1_024;

/// OpenAI reports cache reads in 128-token blocks and routinely leaves the
/// last ~1024 tokens of the previous request uncached, so a byte-identical
/// append still shows a 1024-1300 token shortfall. Across ~34k verified
/// prefix-matching websocket continuations, shortfalls cluster just above
/// 1024; treating them as misses produced constant false alarms.
pub const OPENAI_MIN_MISSED_TOKENS: u64 = 2_048;

/// Gemini implicit caching (direct and via Antigravity OAuth) leaves roughly
/// the last ~2K tokens of the previous request uncached. Byte-identical
/// appends with verified unchanged prefixes showed shortfalls of 826-2057
/// tokens (clustered at 2049), which surfaced as constant false `low_read`
/// alarms under the generic 1024 floor.
pub const GEMINI_MIN_MISSED_TOKENS: u64 = 3_072;

/// Prior tail-gap tolerance for a provider identity (`openai`, `OpenAI`, ...).
/// For implicit-cache providers this is only the seed used until
/// [`TailGapModel`] has learned the session's actual tail gap.
pub fn min_missed_tokens_for_provider(provider: &str) -> u64 {
    min_missed_tokens_for_route(provider, "")
}

/// Prior tail-gap tolerance for a `(provider, model)` pair.
///
/// Direct routes match by provider name (`openai`, `gemini`, `antigravity`).
/// Custom OpenAI-compatible gateways (e.g. `cpa`, `openrouter`, `congee`) carry
/// their own profile label, so when the provider label is not a recognized
/// native family we infer implicit-cache model families from `model`
/// (Gemini -> 3072, OpenAI GPT/o-series -> 2048). Explicit-breakpoint routes
/// (`claude`/`anthropic`) keep the strict 1024 boundary check.
pub fn min_missed_tokens_for_route(provider: &str, model: &str) -> u64 {
    let provider = provider.trim().to_ascii_lowercase();
    if provider.starts_with("openai") {
        return OPENAI_MIN_MISSED_TOKENS;
    }
    if provider.starts_with("antigravity") || provider.starts_with("gemini") {
        return GEMINI_MIN_MISSED_TOKENS;
    }
    if provider == "claude" || provider == "anthropic" {
        return MIN_MISSED_TOKENS;
    }
    match implicit_model_family(model) {
        Some(ImplicitModelFamily::Gemini) => GEMINI_MIN_MISSED_TOKENS,
        Some(ImplicitModelFamily::OpenAI) => OPENAI_MIN_MISSED_TOKENS,
        None => MIN_MISSED_TOKENS,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImplicitModelFamily {
    Gemini,
    OpenAI,
}

fn implicit_model_family(model: &str) -> Option<ImplicitModelFamily> {
    let normalized = model.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return None;
    }
    let tail = normalized.rsplit('/').next().unwrap_or(&normalized);
    if tail.contains("gemini") {
        Some(ImplicitModelFamily::Gemini)
    } else if tail.starts_with("gpt-")
        || tail.starts_with("codex")
        || tail.starts_with("o1")
        || tail.starts_with("o3")
        || tail.starts_with("o4")
    {
        Some(ImplicitModelFamily::OpenAI)
    } else {
        None
    }
}

/// Providers whose prompt cache is implicit (automatic prefix caching). They
/// never cache up to the exact end of the previous request, so the shortfall
/// against that boundary is a normal tail gap, not a loss. Explicit-breakpoint
/// providers (Anthropic) cache exactly and keep the strict boundary check.
pub fn provider_caches_implicitly(provider: &str) -> bool {
    route_caches_implicitly(provider, "")
}

/// Model-aware version of [`provider_caches_implicitly`] so Gemini and GPT
/// models served through custom gateways (`cpa`, `openrouter`, etc.) get the
/// same implicit tail-gap learning as direct routes.
pub fn route_caches_implicitly(provider: &str, model: &str) -> bool {
    let provider = provider.trim().to_ascii_lowercase();
    if provider.starts_with("openai")
        || provider.starts_with("antigravity")
        || provider.starts_with("gemini")
    {
        return true;
    }
    if provider == "claude" || provider == "anthropic" {
        return false;
    }
    implicit_model_family(model).is_some()
}

/// Clean tail gaps needed before the learned tolerance replaces the prior.
const TAIL_GAP_MIN_SAMPLES: usize = 4;
const TAIL_GAP_WINDOW: usize = 32;

/// Learns the normal tail gap of an implicit-cache provider and flags only
/// real losses:
/// 1. Regression: the cache read shrank versus the previous request's read.
///    An append-only conversation must read at least as much as last time.
/// 2. Outlier: the gap to the previous boundary exceeds what this session
///    normally shows. This also catches a stalled cache, whose gap keeps
///    growing while reads stay flat.
#[derive(Debug, Clone, Default)]
pub struct TailGapModel {
    provider: String,
    model: String,
    gaps: std::collections::VecDeque<u64>,
    prev_read: Option<u64>,
}

impl TailGapModel {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Allowed gap to the previous boundary before it counts as a miss.
    pub fn tolerance(&self, provider: &str) -> u64 {
        self.tolerance_for_route(provider, "")
    }

    /// Model-aware allowed gap to the previous boundary before it counts as a miss.
    pub fn tolerance_for_route(&self, provider: &str, model: &str) -> u64 {
        let prior = min_missed_tokens_for_route(provider, model);
        if !route_caches_implicitly(provider, model) {
            return prior;
        }
        let learned_max = if self.same_route(provider, model) {
            self.gaps.iter().copied().max()
        } else {
            None
        };
        match learned_max {
            Some(max) if self.gaps.len() >= TAIL_GAP_MIN_SAMPLES => {
                // Headroom over the largest normal gap, bounded so a run of
                // odd samples can never hide a real loss.
                (max + (max / 4).max(512)).clamp(MIN_MISSED_TOKENS, prior * 4)
            }
            Some(max) => prior.max(max + 512).min(prior * 4),
            None => prior,
        }
    }

    /// Whether a shortfall of `expected - read` is a real cache loss.
    pub fn is_miss(&self, provider: &str, expected: u64, read: u64) -> bool {
        self.is_miss_for_route(provider, "", expected, read)
    }

    /// Model-aware version of [`Self::is_miss`].
    pub fn is_miss_for_route(&self, provider: &str, model: &str, expected: u64, read: u64) -> bool {
        let missed = expected.saturating_sub(read);
        if missed < MIN_MISSED_TOKENS {
            return false;
        }
        if !route_caches_implicitly(provider, model) {
            return missed >= min_missed_tokens_for_route(provider, model);
        }
        if self.same_route(provider, model)
            && let Some(prev) = self.prev_read
            && read.saturating_add(MIN_MISSED_TOKENS) <= prev
        {
            return true;
        }
        missed > self.tolerance_for_route(provider, model)
    }

    /// Record a completed request. Flagged misses never train the model.
    pub fn observe(&mut self, provider: &str, expected: u64, read: u64, flagged: bool) {
        self.observe_for_route(provider, "", expected, read, flagged);
    }

    /// Model-aware version of [`Self::observe`].
    pub fn observe_for_route(
        &mut self,
        provider: &str,
        model: &str,
        expected: u64,
        read: u64,
        flagged: bool,
    ) {
        if !self.same_route(provider, model) {
            self.reset();
            self.provider = provider.to_string();
            self.model = model.to_string();
        }
        if !flagged && expected > 0 && route_caches_implicitly(provider, model) {
            self.gaps.push_back(expected.saturating_sub(read));
            if self.gaps.len() > TAIL_GAP_WINDOW {
                self.gaps.pop_front();
            }
        }
        self.prev_read = Some(read);
    }

    fn same_route(&self, provider: &str, model: &str) -> bool {
        self.provider == provider && self.model == model
    }
}

/// Whether a provider drops its conversation prompt cache when the UTC date
/// changes. Observed on Anthropic: every session whose consecutive requests
/// straddle 00:00 UTC reads back only the tools/system prefix, even seconds
/// apart with a byte-identical prefix. (15 of 15 such straddles missed across
/// four days of logs, versus ~2% of same-day requests.) The harness cannot
/// avoid it, so such misses are attributed instead of reported as unexplained.
pub fn provider_rolls_cache_daily(provider: &str) -> bool {
    matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "anthropic" | "claude"
    )
}

/// UTC calendar day number, used to detect the provider's daily cache rollover.
pub fn utc_day_now() -> i64 {
    utc_day_of(std::time::SystemTime::now())
}

pub fn utc_day_of(time: std::time::SystemTime) -> i64 {
    match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(elapsed) => (elapsed.as_secs() / 86_400) as i64,
        Err(before) => -((before.duration().as_secs() / 86_400) as i64) - 1,
    }
}

/// Prompt-shape signature for one provider request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestSignature {
    pub system_static_hash: u64,
    pub tools_hash: u64,
    pub tool_count: usize,
    pub messages_hash: u64,
    pub message_hashes: Vec<u64>,
    pub message_count: usize,
}

impl RequestSignature {
    /// Positive evidence requires complete per-message fingerprints, not an
    /// absent signature or an aggregate-hash fallback.
    pub fn checked_prefix_unchanged(&self, previous: &RequestSignature) -> bool {
        previous.message_count > 0
            && previous.system_static_hash != 0
            && previous.tools_hash != 0
            && previous.message_hashes.len() == previous.message_count
            && self.message_hashes.len() == self.message_count
            && self.system_static_hash == previous.system_static_hash
            && self.tools_hash == previous.tools_hash
            && self.tool_count == previous.tool_count
            && self.extends(previous)
    }

    /// Whether `self` extends `previous` without modifying earlier messages.
    pub fn extends(&self, previous: &RequestSignature) -> bool {
        if previous.message_count > self.message_count {
            return false;
        }
        if !previous.message_hashes.is_empty() && !self.message_hashes.is_empty() {
            return self.message_hashes.len() >= previous.message_hashes.len()
                && self.message_hashes[..previous.message_hashes.len()] == previous.message_hashes;
        }
        previous.message_count == self.message_count && previous.messages_hash == self.messages_hash
    }
}

/// Provider identity and cache retention for one request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestRoute {
    pub provider: String,
    pub model: String,
    pub upstream_provider: Option<String>,
    /// OAuth account label bound to the request, when the route is account-scoped.
    /// Provider prompt caches are per account, so a failover to another
    /// account (for example after a 429) always starts cold.
    pub account: Option<String>,
    /// Expected cache retention in seconds, when known.
    pub cache_ttl_secs: Option<u64>,
    /// Whether `cache_ttl_secs` is only an estimate (never treat as hard expiry).
    pub ttl_is_estimate: bool,
}

/// Why a request missed the cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissReason {
    ProviderSwitch,
    AccountSwitch,
    ModelSwitch,
    UpstreamSwitch,
    Expired,
    DailyRollover,
    SystemChanged,
    ToolsChanged,
    PrefixChanged,
    Compaction,
    ZeroRead,
    LowRead,
}

impl MissReason {
    /// Stable snake_case identifier used on the wire.
    pub fn id(self) -> &'static str {
        match self {
            Self::ProviderSwitch => "provider_switch",
            Self::AccountSwitch => "account_switch",
            Self::ModelSwitch => "model_switch",
            Self::UpstreamSwitch => "upstream_switch",
            Self::Expired => "expired",
            Self::DailyRollover => "daily_rollover",
            Self::SystemChanged => "system_changed",
            Self::ToolsChanged => "tools_changed",
            Self::PrefixChanged => "prefix_changed",
            Self::Compaction => "compaction",
            Self::ZeroRead => "zero_read",
            Self::LowRead => "low_read",
        }
    }

    /// Human-readable explanation.
    pub fn detail(self) -> &'static str {
        match self {
            Self::ProviderSwitch => "provider changed",
            Self::AccountSwitch => "account changed; prompt caches are per account",
            Self::ModelSwitch => "model changed",
            Self::UpstreamSwitch => "upstream provider changed",
            Self::Expired => "cache expired",
            Self::DailyRollover => {
                "provider resets its prompt cache at 00:00 UTC; not avoidable by the harness"
            }
            Self::SystemChanged => "system prompt changed mid-session",
            Self::ToolsChanged => "tool set changed mid-session",
            Self::PrefixChanged => "an earlier message was modified",
            Self::Compaction => "provider automatically compacted the context",
            Self::ZeroRead => "provider reported no cache read",
            Self::LowRead => "provider read only part of the cache",
        }
    }

    /// Whether the harness itself changed the cached prefix. These should
    /// essentially never happen and indicate a bug unless documented.
    pub fn harness_caused(self) -> bool {
        matches!(
            self,
            Self::SystemChanged | Self::ToolsChanged | Self::PrefixChanged
        )
    }
}

/// A classified cache miss for one completed request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KvCacheMiss {
    pub reason: MissReason,
    /// Checked system, tool and prior-message fingerprints are unchanged.
    /// This is evidence about the prefix, not proof of a provider-side cause.
    pub prefix_unchanged: bool,
    /// Tokens expected to be served from cache (previous reusable boundary).
    pub expected_tokens: u64,
    /// Tokens the provider reported as read from cache.
    pub read_tokens: u64,
    /// Estimated shortfall against the previous reusable prefix. A compaction
    /// changes that prefix, so this is not measured resent or avoidable input.
    pub missed_tokens: u64,
    /// Documented intentional invalidation that explains a harness-caused miss.
    pub documented_cause: Option<String>,
    /// Specific explanation (what changed, from what to what, timing).
    pub detail: String,
}

impl KvCacheMiss {
    /// One-line summary suitable for any client to display.
    pub fn message(&self) -> String {
        if self.reason == MissReason::Compaction {
            return format!(
                "KV cache refresh [provider_auto_compaction]: provider compacted the context; rebuilding cache is expected (previous reusable prefix ~{} tokens, cache read {}).",
                format_token_count(self.expected_tokens),
                format_token_count(self.read_tokens)
            );
        }
        let tokens = format_token_count(self.missed_tokens);
        let prefix_tag = if self.prefix_unchanged {
            " [prefix unchanged]"
        } else {
            ""
        };
        let detail = if self.detail.is_empty() {
            self.reason.detail()
        } else {
            self.detail.as_str()
        };
        match (&self.documented_cause, self.reason.harness_caused()) {
            (Some(cause), _) => {
                format!("KV cache refresh [{cause}]: ~{tokens} tokens resent ({detail}).")
            }
            (None, true) => format!(
                "KV cache miss [{}]: ~{tokens} tokens resent ({detail}). This is likely a harness bug.",
                self.reason.id()
            ),
            (None, false) => format!(
                "KV cache miss [{}]{prefix_tag}: ~{tokens} tokens resent ({detail}).",
                self.reason.id()
            ),
        }
    }
}

/// Human-friendly token count: `987`, `4.12K`, `33.1K`, `336K`, `1.25M`.
pub fn format_token_count(value: u64) -> String {
    fn trim(text: String) -> String {
        if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            text
        }
    }
    let v = value as f64;
    if value >= 1_000_000 {
        format!("{}M", trim(format!("{:.2}", v / 1_000_000.0)))
    } else if value >= 100_000 {
        format!("{}K", (v / 1_000.0).round() as u64)
    } else if value >= 10_000 {
        format!("{}K", trim(format!("{:.1}", v / 1_000.0)))
    } else if value >= 1_000 {
        format!("{}K", trim(format!("{:.2}", v / 1_000.0)))
    } else {
        value.to_string()
    }
}

/// Compact duration for diagnostics: `45s`, `6m 2s`, `1h 5m`.
pub fn format_duration_secs(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        let (m, s) = (secs / 60, secs % 60);
        if s == 0 {
            format!("{m}m")
        } else {
            format!("{m}m {s}s")
        }
    } else {
        let (h, m) = (secs / 3_600, (secs % 3_600) / 60);
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h {m}m")
        }
    }
}

fn or_unknown(value: Option<&str>) -> &str {
    value.filter(|v| !v.is_empty()).unwrap_or("default")
}

/// Inputs for a specific, human-readable explanation of one cache miss.
#[derive(Debug, Clone, Copy)]
pub struct MissContext<'a> {
    pub old_provider: &'a str,
    pub new_provider: &'a str,
    pub old_model: &'a str,
    pub new_model: &'a str,
    pub old_account: Option<&'a str>,
    pub new_account: Option<&'a str>,
    pub old_upstream: Option<&'a str>,
    pub new_upstream: Option<&'a str>,
    /// Seconds between the previous request completing and this one starting.
    pub idle_secs: Option<u64>,
    pub ttl_secs: Option<u64>,
    pub ttl_is_estimate: bool,
    pub expected_tokens: u64,
    pub read_tokens: u64,
    /// Index of the first previously sent message that changed, when known.
    pub first_changed_message: Option<usize>,
}

impl MissContext<'_> {
    fn timing(&self) -> String {
        let idle = self
            .idle_secs
            .map(|s| format!("{} after the previous call", format_duration_secs(s)));
        let ttl = self.ttl_secs.map(|t| {
            format!(
                "{}TTL {}",
                if self.ttl_is_estimate {
                    "estimated "
                } else {
                    ""
                },
                format_duration_secs(t)
            )
        });
        match (idle, ttl) {
            (Some(i), Some(t)) => format!("{i}, within {t}"),
            (Some(i), None) => i,
            (None, Some(t)) => t,
            (None, None) => String::new(),
        }
    }
}

/// Specific explanation for a classified miss: what changed, from what to
/// what, and the timing that rules other causes in or out.
pub fn describe_miss(reason: MissReason, ctx: &MissContext<'_>) -> String {
    let prefix = format_token_count(ctx.expected_tokens);
    let read = format_token_count(ctx.read_tokens);
    match reason {
        MissReason::ProviderSwitch => format!(
            "provider switched {} -> {}; caches are not shared across providers",
            ctx.old_provider, ctx.new_provider
        ),
        MissReason::AccountSwitch => format!(
            "account switched {} -> {} (e.g. failover after a rate limit); prompt caches are per account",
            or_unknown(ctx.old_account),
            or_unknown(ctx.new_account)
        ),
        MissReason::ModelSwitch => format!(
            "model switched {} -> {}; caches are per model",
            ctx.old_model, ctx.new_model
        ),
        MissReason::UpstreamSwitch => format!(
            "upstream route switched {} -> {}; cache lives on the previous upstream",
            or_unknown(ctx.old_upstream),
            or_unknown(ctx.new_upstream)
        ),
        MissReason::Expired => match (ctx.idle_secs, ctx.ttl_secs) {
            (Some(idle), Some(ttl)) => format!(
                "idle {} exceeded the {} cache TTL",
                format_duration_secs(idle),
                format_duration_secs(ttl)
            ),
            _ => "cache retention elapsed".to_string(),
        },
        MissReason::DailyRollover => {
            "provider resets its prompt cache at 00:00 UTC; not avoidable by the harness"
                .to_string()
        }
        MissReason::SystemChanged => "system prompt changed mid-session".to_string(),
        MissReason::ToolsChanged => "tool set changed mid-session".to_string(),
        MissReason::PrefixChanged => match ctx.first_changed_message {
            Some(index) => {
                format!("earlier message #{index} was modified, invalidating everything after it")
            }
            None => "an earlier message was modified".to_string(),
        },
        MissReason::Compaction => "provider automatically compacted the context".to_string(),
        MissReason::ZeroRead | MissReason::LowRead => {
            let timing = ctx.timing();
            let timing = if timing.is_empty() {
                String::new()
            } else {
                format!(" {timing}")
            };
            let same = if ctx.old_account.is_some() && ctx.new_account.is_some() {
                "provider, model, account"
            } else {
                "provider, model"
            };
            format!(
                "provider read {read} of the {prefix}-token prefix{timing}; no detected change to {same}, system prompt, tools or message prefix; cause unconfirmed (possible provider routing, eviction or cache-boundary differences)"
            )
        }
    }
}

#[derive(Debug, Clone)]
struct Baseline {
    route: RequestRoute,
    signature: RequestSignature,
    reusable_cache_tokens: u64,
    completed_at: Instant,
    /// UTC day on which the baseline request was sent (its cache was written).
    utc_day: i64,
}

#[derive(Debug, Clone)]
struct Pending {
    route: RequestRoute,
    signature: RequestSignature,
    provider_compaction: bool,
    utc_day: i64,
    started_at: Instant,
}

/// Per-session miss detector. Reset whenever the provider-facing transcript is
/// intentionally replaced (compaction, rewind, clear).
#[derive(Debug, Clone, Default)]
pub struct KvCacheMonitor {
    baseline: Option<Baseline>,
    pending: Option<Pending>,
    tail: TailGapModel,
}

impl KvCacheMonitor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.baseline = None;
        self.pending = None;
        self.tail.reset();
    }

    pub fn begin_request(&mut self, route: RequestRoute, signature: RequestSignature) {
        self.begin_request_on_day(route, signature, utc_day_now());
    }

    /// [`Self::begin_request`] with an explicit UTC day (for tests).
    pub fn begin_request_on_day(
        &mut self,
        route: RequestRoute,
        signature: RequestSignature,
        utc_day: i64,
    ) {
        self.pending = Some(Pending {
            route,
            signature,
            provider_compaction: false,
            utc_day,
            started_at: Instant::now(),
        });
    }

    /// Mark compaction evidenced by the completed provider stream, not by a
    /// guessed token-count drop. This applies only to the current request.
    pub fn note_provider_compaction(&mut self) {
        if let Some(pending) = self.pending.as_mut() {
            pending.provider_compaction = true;
        }
    }

    /// Record completed usage. `reusable_cache_tokens` is the reusable cache
    /// boundary (read plus write, excluding uncached input for split accounting).
    /// `read_tokens` is `None` when the provider did not report cache reads,
    /// which is never treated as a miss.
    pub fn finish_request(
        &mut self,
        reusable_cache_tokens: u64,
        read_tokens: Option<u64>,
    ) -> Option<KvCacheMiss> {
        let pending = self.pending.take()?;
        let miss = self
            .baseline
            .as_ref()
            .and_then(|baseline| classify(baseline, &pending, read_tokens, &self.tail));
        if let (Some(baseline), Some(read)) = (self.baseline.as_ref(), read_tokens) {
            self.tail.observe_for_route(
                &pending.route.provider,
                &pending.route.model,
                baseline.reusable_cache_tokens,
                read,
                miss.is_some(),
            );
        }
        if reusable_cache_tokens > 0 {
            self.baseline = Some(Baseline {
                route: pending.route,
                signature: pending.signature,
                reusable_cache_tokens,
                completed_at: Instant::now(),
                utc_day: pending.utc_day,
            });
        }
        miss
    }
}

fn classify(
    baseline: &Baseline,
    pending: &Pending,
    read_tokens: Option<u64>,
    tail: &TailGapModel,
) -> Option<KvCacheMiss> {
    let read_tokens = read_tokens?;
    let expected = baseline.reusable_cache_tokens;
    if expected == 0 {
        return None;
    }
    let missed = expected.saturating_sub(read_tokens);
    if !tail.is_miss_for_route(
        &pending.route.provider,
        &pending.route.model,
        expected,
        read_tokens,
    ) {
        return None;
    }
    let reason = reason(baseline, pending, read_tokens)?;
    let documented_cause = if reason == MissReason::Compaction {
        Some("provider_auto_compaction".to_string())
    } else if reason == MissReason::DailyRollover {
        Some("provider_daily_rollover".to_string())
    } else {
        reason
            .harness_caused()
            .then(|| crate::cache_invalidation::most_recent_since(baseline.completed_at))
            .flatten()
            .map(|cause| cause.source.to_string())
    };
    let (old, new) = (&baseline.route, &pending.route);
    let detail = describe_miss(
        reason,
        &MissContext {
            old_provider: &old.provider,
            new_provider: &new.provider,
            old_model: &old.model,
            new_model: &new.model,
            old_account: old.account.as_deref(),
            new_account: new.account.as_deref(),
            old_upstream: old.upstream_provider.as_deref(),
            new_upstream: new.upstream_provider.as_deref(),
            idle_secs: Some(
                pending
                    .started_at
                    .saturating_duration_since(baseline.completed_at)
                    .as_secs(),
            ),
            ttl_secs: old.cache_ttl_secs,
            ttl_is_estimate: old.ttl_is_estimate,
            expected_tokens: expected,
            read_tokens,
            first_changed_message: pending
                .signature
                .message_hashes
                .iter()
                .zip(baseline.signature.message_hashes.iter())
                .position(|(a, b)| a != b),
        },
    );
    Some(KvCacheMiss {
        reason,
        prefix_unchanged: matches!(reason, MissReason::LowRead | MissReason::ZeroRead)
            && pending
                .signature
                .checked_prefix_unchanged(&baseline.signature),
        expected_tokens: expected,
        read_tokens,
        missed_tokens: missed,
        documented_cause,
        detail,
    })
}

fn reason(baseline: &Baseline, pending: &Pending, read: u64) -> Option<MissReason> {
    let (old, new) = (&baseline.route, &pending.route);
    if old.provider != new.provider {
        return Some(MissReason::ProviderSwitch);
    }
    if old.account.is_some() && new.account.is_some() && old.account != new.account {
        return Some(MissReason::AccountSwitch);
    }
    if old.model != new.model {
        return Some(MissReason::ModelSwitch);
    }
    if old.upstream_provider.is_some()
        && new.upstream_provider.is_some()
        && old.upstream_provider != new.upstream_provider
    {
        return Some(MissReason::UpstreamSwitch);
    }
    if let Some(ttl) = old.cache_ttl_secs
        && !old.ttl_is_estimate
        && baseline.completed_at.elapsed() >= Duration::from_secs(ttl)
    {
        return Some(MissReason::Expired);
    }
    let (prev, cur) = (&baseline.signature, &pending.signature);
    if prev.system_static_hash != cur.system_static_hash {
        return Some(MissReason::SystemChanged);
    }
    if prev.tools_hash != cur.tools_hash || prev.tool_count != cur.tool_count {
        return Some(MissReason::ToolsChanged);
    }
    // Route, expiry, system and tools changes remain independently actionable.
    // Native compaction explains a transcript-prefix or cache-read loss only.
    if pending.provider_compaction {
        return Some(MissReason::Compaction);
    }
    if !cur.extends(prev) {
        return Some(MissReason::PrefixChanged);
    }
    // Harness-caused changes above stay visible as bugs. Only an otherwise
    // clean append that straddles 00:00 UTC is attributed to the provider.
    if baseline.utc_day != pending.utc_day && provider_rolls_cache_daily(&new.provider) {
        return Some(MissReason::DailyRollover);
    }
    if read == 0 {
        return Some(MissReason::ZeroRead);
    }
    // The absolute tolerance was already checked against the reusable boundary.
    // A large warm prefix must not hide a real small cache loss.
    Some(MissReason::LowRead)
}

#[cfg(test)]
#[path = "kv_cache_monitor_tests.rs"]
mod tests;
