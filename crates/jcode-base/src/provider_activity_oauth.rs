//! Recorded OAuth usage, deliberately separate from the API-key spend ledger.
//! A stable sidecar lock serializes read/modify/atomic-replace across processes.
use crate::provider::pricing::UsagePricing;
use chrono::{DateTime, Local, Utc};
use jcode_core::util::format_number_u64;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs::OpenOptions, path::Path};

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Totals {
    requests: u64,
    input: u64,
    output: u64,
    // At least one response reported this direction, including explicit zero.
    // None is reserved for ledgers predating directional evidence.
    #[serde(skip_serializing_if = "Option::is_none")]
    input_reported: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_reported: Option<bool>,
    cached: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    cache_creation: u64,
    known_usd: f64,
    unpriced_requests: u64,
    incomplete_requests: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

fn format_usage_tokens(tokens: u64) -> String {
    for (unit, suffix) in [
        (1_000_000_000_000_000_000_u64, "Quint"),
        (1_000_000_000_000_000, "Quad"),
        (1_000_000_000_000, "Tril"),
        (1_000_000_000, "Bil"),
        (1_000_000, "Mil"),
    ] {
        if tokens >= unit {
            return format!("{:.3} {}", tokens as f64 / unit as f64, suffix);
        }
    }
    format_number_u64(tokens)
}

impl Totals {
    fn reported(&self) -> (bool, bool) {
        // A legacy zero is ambiguous unless at least one request was complete.
        let complete = self.requests > self.incomplete_requests;
        (
            self.input_reported.unwrap_or(complete || self.input > 0),
            self.output_reported.unwrap_or(complete || self.output > 0),
        )
    }

    fn add(&mut self, other: &Self) {
        let (input, output) = self.reported();
        let (more_input, more_output) = other.reported();
        self.input_reported = Some(input || more_input);
        self.output_reported = Some(output || more_output);
        self.requests = self.requests.saturating_add(other.requests);
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.cached = self.cached.saturating_add(other.cached);
        self.cache_creation = self.cache_creation.saturating_add(other.cache_creation);
        self.known_usd += other.known_usd;
        self.unpriced_requests = self
            .unpriced_requests
            .saturating_add(other.unpriced_requests);
        self.incomplete_requests = self
            .incomplete_requests
            .saturating_add(other.incomplete_requests);
    }

    fn display(&self) -> String {
        if self.requests == 0 {
            return "No recorded usage".into();
        }
        let estimate = if self.known_usd > 0.0 && self.known_usd < 0.01 {
            "<$0.01 est.".to_string()
        } else {
            format!("${:.2} est.", self.known_usd)
        };
        let cost = if self.unpriced_requests == self.requests && self.known_usd == 0.0 {
            format!(
                "cost unknown ({} unpriced)",
                format_number_u64(self.unpriced_requests)
            )
        } else if self.unpriced_requests > 0 {
            format!(
                "{} + unknown cost ({} unpriced)",
                estimate,
                format_number_u64(self.unpriced_requests)
            )
        } else {
            estimate
        };
        let partial = if self.incomplete_requests > 0 {
            " · partial tokens"
        } else {
            ""
        };
        let (input, output) = self.reported();
        if !input && !output && self.cached == 0 && self.cache_creation == 0 {
            return format!("tokens unknown · {cost}{partial}");
        }
        let direction = |reported: bool, count| {
            if reported {
                format_usage_tokens(count)
            } else {
                "unknown".into()
            }
        };
        let cached = if self.cached > 0 {
            format!(" · {} cached", format_usage_tokens(self.cached))
        } else {
            String::new()
        };
        let created = if self.cache_creation > 0 {
            format!(
                " · {} cache creation",
                format_usage_tokens(self.cache_creation)
            )
        } else {
            String::new()
        };
        format!(
            "{} in · {} out{}{} · {}{}",
            direction(input, self.input),
            direction(output, self.output),
            cached,
            created,
            cost,
            partial
        )
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct AccountUsage {
    first_recorded: Option<i64>,
    lifetime: Totals,
    // Local calendar dates, not fixed 24-hour windows, so DST is respected.
    days: BTreeMap<String, Totals>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Store {
    accounts: BTreeMap<String, AccountUsage>,
}

fn path() -> anyhow::Result<std::path::PathBuf> {
    Ok(crate::storage::jcode_dir()?.join("openai_oauth_usage.json"))
}

fn load(path: &Path) -> anyhow::Result<Store> {
    load_store(path, false)
}

fn load_store(path: &Path, locked_for_update: bool) -> anyhow::Result<Store> {
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Store::default()),
        Err(error) => return Err(error.into()),
    };
    // storage::read_json repairs the primary in place. A /usage reader doing
    // that could overwrite a concurrent writer's freshly committed totals.
    serde_json::from_slice(&data).or_else(|error| {
        let backup = path.with_extension("bak");
        if !backup.try_exists()? {
            return Err(error.into());
        }
        let recovered = serde_json::from_slice(&std::fs::read(&backup)?)?;
        if locked_for_update {
            // write_json rotates the primary into .bak. Promote the good copy
            // first, so even a failed write cannot leave only corrupt data.
            std::fs::rename(backup, path)?;
        }
        Ok(recovered)
    })
}

fn update(path: &Path, label: &str, totals: &Totals, now: DateTime<Local>) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut store = load_store(path, true)?;
    let account = store.accounts.entry(label.to_string()).or_default();
    account.first_recorded = Some(
        account
            .first_recorded
            .map_or(now.timestamp(), |first| first.min(now.timestamp())),
    );
    account.lifetime.add(totals);
    account
        .days
        .entry(now.format("%Y-%m-%d").to_string())
        .or_default()
        .add(totals);
    crate::storage::write_json(path, &store)?;
    Ok(()) // Dropping the stable lock file releases the OS lock.
}

fn openai_priced_usage(
    model: &str,
    tier: Option<&str>,
    input: Option<u64>,
    output: Option<u64>,
    cached: Option<u64>,
    created: Option<u64>,
) -> Totals {
    let cached = cached.unwrap_or(0);
    let created = created.unwrap_or(0);
    let complete = input
        .zip(output)
        .is_some_and(|(n, _)| cached.checked_add(created).is_some_and(|c| c <= n));
    let cost = input.zip(output).and_then(|(i, o)| {
        UsagePricing::resolve("openai:api-key", model, tier)?.cost_for_usage(i, o, cached, created)
    });
    Totals {
        requests: 1,
        input: input.unwrap_or(0),
        output: output.unwrap_or(0),
        input_reported: Some(input.is_some()),
        output_reported: Some(output.is_some()),
        cached,
        cache_creation: created,
        known_usd: cost.unwrap_or(0.0),
        unpriced_requests: u64::from(cost.is_none()),
        incomplete_requests: u64::from(!complete),
    }
}

/// Record an authoritative Responses API terminal usage event. `input` includes
/// cached input and `output` includes reasoning. This is not subscription spend.
/// The caller must capture the credential label before sending the request and
/// call once per response, not from a UI or from cumulative session usage.
pub fn record_openai_oauth_usage(
    label: &str,
    model: &str,
    tier: Option<&str>,
    input: Option<u64>,
    output: Option<u64>,
    cached: Option<u64>,
) {
    record_openai_oauth_usage_with_writes(label, model, tier, input, output, cached, None)
}

/// Responses reports cache reads and writes *inside* input. Never infer writes
/// from uncached tokens or add reasoning tokens to the output a second time.
pub fn record_openai_oauth_usage_with_writes(
    label: &str,
    model: &str,
    tier: Option<&str>,
    input: Option<u64>,
    output: Option<u64>,
    cached: Option<u64>,
    created: Option<u64>,
) {
    if label.trim().is_empty() {
        return;
    }
    let totals = openai_priced_usage(model, tier, input, output, cached, created);
    let result = path().and_then(|path| update(&path, label, &totals, Local::now()));
    if let Err(error) = result {
        crate::logging::warn(&format!(
            "Could not persist recorded ChatGPT usage: {error}"
        ));
    }
}

/// Today means since local midnight. Lifetime means recorded usage since this
/// tracker began, not the account's lifetime subscription usage or billed cost.
/// Unknown prices are explicitly reported, never silently presented as zero.
pub fn openai_oauth_usage_summary(label: &str) -> Vec<(String, String)> {
    let store = match path().and_then(|path| load(&path)) {
        Ok(store) => store,
        Err(_) => {
            return ["Today", "Lifetime"]
                .into_iter()
                .map(|key| (key.into(), "Usage unavailable (unreadable ledger)".into()))
                .collect();
        }
    };
    summary(&store, label, Local::now())
}

fn anthropic_path() -> anyhow::Result<std::path::PathBuf> {
    Ok(crate::storage::jcode_dir()?.join("anthropic_oauth_usage.json"))
}

#[allow(clippy::too_many_arguments)]
fn anthropic_priced_usage(
    model: &str,
    input: Option<u64>,
    output: Option<u64>,
    cache_read: Option<u64>,
    cache_creation: Option<u64>,
    tier: Option<&str>,
    cache_creation_5m: Option<u64>,
    cache_creation_1h: Option<u64>,
) -> Totals {
    let cached = cache_read.unwrap_or(0);
    let five = cache_creation_5m.unwrap_or(0);
    let hour = cache_creation_1h.unwrap_or(0);
    let created = cache_creation
        .or_else(|| five.checked_add(hour))
        .unwrap_or(0);
    let complete = input.zip(output).is_some_and(|(n, _)| {
        n.checked_add(cached)
            .and_then(|n| n.checked_add(created))
            .is_some()
    });
    let cost = input.zip(output).and_then(|(i, o)| {
        UsagePricing::resolve("claude:api-key", model, tier)?
            .anthropic_cost(i, o, cached, created, five, hour)
    });
    Totals {
        requests: 1,
        input: input
            .unwrap_or(0)
            .saturating_add(cached)
            .saturating_add(created),
        output: output.unwrap_or(0),
        input_reported: Some(input.is_some()),
        output_reported: Some(output.is_some()),
        cached,
        cache_creation: created,
        known_usd: cost.map_or(0.0, |(usd, _)| usd),
        unpriced_requests: u64::from(!matches!(cost, Some((_, true)))),
        incomplete_requests: u64::from(!complete),
    }
}

/// Record one authoritative Anthropic OAuth completion against its captured
/// credential label. Input excludes both cache reads and cache creation.
/// Tier is passed to the shared pricing helper. Cache-write costs are known
/// only when the 5-minute and 1-hour breakdown sums to total cache creation.
#[allow(clippy::too_many_arguments)]
pub fn record_anthropic_oauth_usage(
    label: &str,
    model: &str,
    input: Option<u64>,
    output: Option<u64>,
    cache_read: Option<u64>,
    cache_creation: Option<u64>,
    tier: Option<&str>,
    cache_creation_5m: Option<u64>,
    cache_creation_1h: Option<u64>,
) {
    if label.trim().is_empty() {
        return;
    }
    let totals = anthropic_priced_usage(
        model,
        input,
        output,
        cache_read,
        cache_creation,
        tier,
        cache_creation_5m,
        cache_creation_1h,
    );
    if let Err(error) =
        anthropic_path().and_then(|path| update(&path, label, &totals, Local::now()))
    {
        crate::logging::warn(&format!(
            "Could not persist recorded Anthropic OAuth usage: {error}"
        ));
    }
}

/// Local-day and lifetime recorded usage, separate from API-key spend.
pub fn anthropic_oauth_usage_summary(label: &str) -> Vec<(String, String)> {
    let store = match anthropic_path().and_then(|path| load(&path)) {
        Ok(store) => store,
        Err(_) => {
            return ["Today", "Lifetime"]
                .into_iter()
                .map(|key| (key.into(), "Usage unavailable (unreadable ledger)".into()))
                .collect();
        }
    };
    summary(&store, label, Local::now())
}

fn summary(store: &Store, label: &str, now: DateTime<Local>) -> Vec<(String, String)> {
    let empty = AccountUsage::default();
    let account = store.accounts.get(label).unwrap_or(&empty);
    let today = account
        .days
        .get(&now.format("%Y-%m-%d").to_string())
        .cloned()
        .unwrap_or_default();
    let mut lifetime = account.lifetime.display();
    if let Some(first) = account
        .first_recorded
        .and_then(|ts| DateTime::<Utc>::from_timestamp(ts, 0))
    {
        lifetime.push_str(&format!(
            " · since {}",
            first.with_timezone(&Local).format("%Y-%m-%d")
        ));
    }
    vec![
        ("Today".into(), today.display()),
        ("Lifetime".into(), lifetime),
        (
            "Tracking".into(),
            "Jcode only · API-equivalent cost, not a bill · today starts at local midnight".into(),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn priced_usage(
        model: &str,
        tier: Option<&str>,
        input: Option<u64>,
        output: Option<u64>,
        cached: Option<u64>,
    ) -> Totals {
        openai_priced_usage(model, tier, input, output, cached, None)
    }

    #[test]
    fn openai_writes_replace_fresh_input_and_survive_aggregation() {
        let usage = openai_priced_usage(
            "gpt-6.3-astra",
            None,
            Some(100_000),
            Some(2_000),
            Some(80_000),
            Some(15_000),
        );
        assert_eq!(
            (usage.input, usage.cached, usage.cache_creation),
            (100_000, 80_000, 15_000)
        );
        assert!((usage.known_usd - 0.302).abs() < 1e-10);
        assert_eq!(usage.unpriced_requests, 0);
        let invalid = openai_priced_usage(
            "gpt-6.2-astra",
            None,
            Some(100),
            Some(10),
            Some(90),
            Some(11),
        );
        assert_eq!(
            (invalid.unpriced_requests, invalid.incomplete_requests),
            (1, 1)
        );
        assert!(invalid.display().contains("cost unknown (1 unpriced)"));
    }

    #[test]
    fn anthropic_totals_cache_pricing_and_unknown_models() {
        let usage = anthropic_priced_usage(
            "claude-sonnet-4-6",
            Some(1_000_000),
            Some(100_000),
            Some(400_000),
            None,
            None,
            None,
            None,
        );
        assert_eq!(usage.input, 1_400_000);
        assert_eq!(usage.cached, 400_000);
        assert!((usage.known_usd - 4.62).abs() < 1e-9);
        assert_eq!(usage.unpriced_requests, 0);
        let writes = anthropic_priced_usage(
            "claude-sonnet-4-6",
            Some(1_000_000),
            Some(100_000),
            Some(400_000),
            Some(200_000),
            None,
            None,
            None,
        );
        assert_eq!(writes.input, 1_600_000);
        assert_eq!(writes.cache_creation, 200_000);
        assert!((writes.known_usd - 4.62).abs() < 1e-9);
        assert_eq!(writes.unpriced_requests, 1);
        assert!(writes.display().contains("200,000 cache creation"));
        assert!(writes.display().contains("$4.62 est. + unknown cost"));
        let unknown = anthropic_priced_usage(
            "future-model",
            Some(10),
            Some(5),
            Some(20),
            Some(30),
            None,
            None,
            None,
        );
        assert_eq!(unknown.input, 60);
        assert_eq!(unknown.known_usd, 0.0);
        assert!(unknown.display().contains("cost unknown"));
        let partial = anthropic_priced_usage(
            "claude-sonnet-4-6",
            None,
            Some(5),
            None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(partial.incomplete_requests, 1);
        assert_eq!(partial.unpriced_requests, 1);
    }

    #[test]
    fn anthropic_accounts_days_and_storage_are_isolated() {
        let dir = tempfile::tempdir().unwrap();
        let anthropic = dir.path().join("anthropic_oauth_usage.json");
        let openai = dir.path().join("openai_oauth_usage.json");
        let before = Local.with_ymd_and_hms(2026, 10, 22, 23, 59, 59).unwrap();
        let after = Local.with_ymd_and_hms(2026, 10, 23, 0, 0, 0).unwrap();
        let usage = anthropic_priced_usage(
            "claude-sonnet-4-6",
            Some(10),
            Some(5),
            Some(20),
            Some(30),
            None,
            None,
            None,
        );
        update(&anthropic, "one", &usage, before).unwrap();
        update(&anthropic, "one", &usage, after).unwrap();
        update(&anthropic, "two", &usage, after).unwrap();
        let store = load(&anthropic).unwrap();
        assert_eq!(store.accounts["one"].lifetime.input, 120);
        assert_eq!(store.accounts["one"].lifetime.cache_creation, 60);
        assert_eq!(store.accounts["two"].lifetime.input, 60);
        assert!(summary(&store, "one", after)[0].1.starts_with("60 in"));
        assert!(
            summary(&store, "absent", after)[0]
                .1
                .contains("No recorded usage")
        );
        assert!(!openai.exists());
        let old = priced_usage("gpt-5.5", None, Some(10), Some(5), None);
        assert!(
            serde_json::to_value(old)
                .unwrap()
                .get("cache_creation")
                .is_none()
        );
    }

    #[test]
    fn anthropic_cache_ttl_and_fast_tier_pricing() {
        for (tier, expected) in [
            (None, 15.875),
            (Some("auto"), 95.25),
            (Some("priority"), 95.25),
        ] {
            let usage = anthropic_priced_usage(
                "claude-opus-4-6",
                Some(1_000_000),
                Some(100_000),
                Some(500_000),
                Some(1_000_000),
                tier,
                Some(500_000),
                Some(500_000),
            );
            assert!((usage.known_usd - expected).abs() < 1e-9);
            assert_eq!(usage.unpriced_requests, 0);
            assert_eq!(usage.input, 2_500_000);
        }
        for (created, five, hour) in [
            (100, Some(99), Some(0)),
            (100, None, None),
            (100, Some(u64::MAX), Some(101)),
            (0, Some(1), Some(0)),
        ] {
            let usage = anthropic_priced_usage(
                "claude-opus-4-6",
                Some(1_000_000),
                Some(0),
                None,
                Some(created),
                None,
                five,
                hour,
            );
            assert_eq!(usage.unpriced_requests, 1);
            assert_eq!(usage.known_usd, 5.0);
        }
        for (five, hour, expected) in [(Some(1_000_000), None, 6.25), (None, Some(1_000_000), 10.0)]
        {
            let usage = anthropic_priced_usage(
                "claude-opus-4-6",
                Some(0),
                Some(0),
                None,
                Some(1_000_000),
                None,
                five,
                hour,
            );
            assert_eq!(usage.known_usd, expected);
            assert_eq!(usage.unpriced_requests, 0);
        }
    }

    #[test]
    fn display_compacts_large_usage_counts() {
        let totals = Totals {
            requests: 12_346,
            input: 12_345_678,
            output: 999,
            cached: 1_234_567,
            cache_creation: 0,
            known_usd: 12.3456,
            unpriced_requests: 12_345,
            incomplete_requests: 1,
            ..Totals::default()
        };
        assert_eq!(
            totals.display(),
            "12.346 Mil in · 999 out · 1.235 Mil cached · $12.35 est. + unknown cost (12,345 unpriced) · partial tokens"
        );
        let max = Totals {
            requests: 1,
            input: u64::MAX,
            ..Totals::default()
        };
        assert!(max.display().starts_with("18.447 Quint in · 0 out"));
    }

    #[test]
    fn compact_token_units_keep_small_counts_exact() {
        for (tokens, expected) in [
            (0, "0"),
            (999_999, "999,999"),
            (1_000_000, "1.000 Mil"),
            (2_456_000_000, "2.456 Bil"),
            (1_000_000_000_000, "1.000 Tril"),
        ] {
            assert_eq!(format_usage_tokens(tokens), expected);
        }
    }

    #[test]
    fn compact_display_omits_empty_cache_and_preserves_small_costs() {
        let totals = Totals {
            requests: 1,
            input: 1_234,
            output: 56,
            known_usd: 0.0001,
            ..Totals::default()
        };
        assert_eq!(totals.display(), "1,234 in · 56 out · <$0.01 est.");
        assert_eq!(Totals::default().display(), "No recorded usage");
    }

    #[test]
    fn cached_input_discount_and_output_semantics() {
        let usage = priced_usage(
            "gpt-5.5",
            None,
            Some(1_000_000),
            Some(100_000),
            Some(400_000),
        );
        assert!((usage.known_usd - 10.9).abs() < 1e-9);
        assert_eq!(usage.input, 1_000_000);
        assert_eq!(usage.output, 100_000);
        let priority = priced_usage(
            "gpt-5.5",
            Some("priority"),
            Some(1_000_000),
            Some(0),
            Some(0),
        );
        assert!((priority.known_usd - 12.5).abs() < 1e-9);
    }

    #[test]
    fn astra_equivalent_cost_uses_actual_context_length_and_tier() {
        let at_limit = priced_usage(
            "gpt-6-astra",
            None,
            Some(272_000),
            Some(1_000),
            Some(100_000),
        );
        assert!((at_limit.known_usd - 1.87).abs() < 1e-9);
        assert_eq!(at_limit.unpriced_requests, 0);
        let above = priced_usage(
            "gpt-6-astra[1m]",
            None,
            Some(272_001),
            Some(1_000),
            Some(100_000),
        );
        assert!((above.known_usd - 3.71502).abs() < 1e-9);
        for (tier, multiplier) in [("flex", 0.5), ("priority", 2.0)] {
            let usage = priced_usage(
                "gpt-6-astra",
                Some(tier),
                Some(272_001),
                Some(1_000),
                Some(100_000),
            );
            assert!((usage.known_usd - 3.71502 * multiplier).abs() < 1e-9);
        }
    }

    #[test]
    fn directional_evidence_distinguishes_reported_zero_from_absence() {
        let model = "claude-sonnet-4-6";
        let claude = |input, output, read| {
            anthropic_priced_usage(model, input, output, read, None, None, None, None)
        };
        for (input, output, tokens) in [
            (None, None, "tokens unknown"),
            (None, Some(9), "unknown in · 9 out"),
            (None, Some(0), "unknown in · 0 out"),
            (Some(0), None, "0 in · unknown out"),
            (Some(0), Some(0), "0 in · 0 out"),
        ] {
            let cost = if input.is_some() && output.is_some() {
                "$0.00 est."
            } else {
                "cost unknown (1 unpriced) · partial tokens"
            };
            for usage in [
                priced_usage("gpt-5.5", None, input, output, None),
                claude(input, output, None),
            ] {
                assert_eq!(usage.display(), format!("{tokens} · {cost}"));
            }
        }
        let cached = claude(None, Some(0), Some(5)).display();
        assert!(cached.starts_with("unknown in · 0 out · 5 cached"));
    }

    #[test]
    fn directional_evidence_survives_legacy_merges_and_late_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.json");
        std::fs::write(
            &path,
            r#"{"accounts":{"one":{"lifetime":{
                "requests":1,"input":0,"output":9,"unpriced_requests":1,"incomplete_requests":1
            }}}}"#,
        )
        .unwrap();
        let today = Local.with_ymd_and_hms(2026, 9, 6, 12, 0, 0).unwrap();
        let prior = Local.with_ymd_and_hms(2026, 9, 5, 12, 0, 0).unwrap();
        let write = |input, output, when| {
            let usage = priced_usage("gpt-5.5", None, input, output, None);
            update(&path, "one", &usage, when).unwrap();
        };
        write(None, Some(0), today);
        let rows = summary(&load(&path).unwrap(), "one", today);
        assert!(rows[1].1.starts_with("unknown in · 9 out"));
        write(Some(0), None, prior);
        write(None, None, today);
        let rows = summary(&load(&path).unwrap(), "one", today);
        assert_eq!(
            rows[0].1,
            "unknown in · 0 out · cost unknown (2 unpriced) · partial tokens"
        );
        assert_eq!(
            rows[1].1,
            "0 in · 9 out · cost unknown (4 unpriced) · partial tokens · since 2026-09-05"
        );

        let mut legacy: Totals =
            serde_json::from_str(r#"{"requests":1,"incomplete_requests":1}"#).unwrap();
        assert!(legacy.display().starts_with("tokens unknown"));
        legacy.requests = 2; // At least one complete measurement, even with old zero counters.
        assert!(legacy.display().starts_with("0 in · 0 out"));
    }

    #[test]
    fn unknown_and_partial_are_not_zero_cost() {
        let unknown = priced_usage("future-model", None, Some(25), Some(10), None);
        assert_eq!(unknown.unpriced_requests, 1);
        assert!(unknown.display().contains("cost unknown"));
        assert!(!unknown.display().contains("$0"));
        let mut mixed = priced_usage("gpt-5.5", None, Some(10), Some(5), None);
        mixed.add(&unknown);
        assert!(mixed.display().contains("+ unknown cost"));
        for usage in [
            priced_usage("gpt-5.5", None, None, Some(1), None),
            priced_usage("gpt-5.5", None, Some(2), Some(1), Some(3)),
        ] {
            assert_eq!(usage.unpriced_requests, 1);
            assert!(usage.display().contains("partial tokens"));
        }
    }

    #[test]
    fn local_midnight_roundtrip_account_isolation_and_no_spend() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.json");
        let before = Local.with_ymd_and_hms(2026, 9, 5, 23, 59, 59).unwrap();
        let after = Local.with_ymd_and_hms(2026, 9, 6, 0, 0, 0).unwrap();
        let usage = priced_usage("gpt-5.5", None, Some(50), Some(20), Some(10));
        update(&path, "one", &usage, before).unwrap();
        update(&path, "one", &usage, after).unwrap();
        update(&path, "two", &usage, after).unwrap();
        let store = load(&path).unwrap();
        let rows = summary(&store, "one", after);
        assert!(rows[0].1.contains("50 in · 20 out"));
        assert!(rows[1].1.contains("100 in · 40 out"));
        assert!(rows[1].1.contains("since 2026-09-05"));
        assert_eq!(rows[2].0, "Tracking");
        assert!(rows[2].1.contains("not a bill"));
        assert!(rows[2].1.contains("local midnight"));
        assert!(!rows[0].1.contains("not a bill"));
        assert_eq!(store.accounts["two"].lifetime.input, 50);
        assert!(
            summary(&store, "absent", after)[0]
                .1
                .contains("No recorded usage")
        );
        assert!(!std::fs::read_to_string(path).unwrap().contains("spend"));
    }

    #[test]
    fn concurrent_writers_preserve_every_increment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.json");
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let path = &path;
                scope.spawn(move || {
                    for _ in 0..10 {
                        update(
                            path,
                            "one",
                            &priced_usage("gpt-5.5", None, Some(1), Some(2), None),
                            Local::now(),
                        )
                        .unwrap();
                    }
                });
            }
        });
        let store = load(&path).unwrap();
        assert_eq!(store.accounts["one"].lifetime.requests, 80);
        assert_eq!(store.accounts["one"].lifetime.output, 160);
    }

    #[test]
    fn process_writer_child() {
        let Some(path) = jcode_env::var_os("JCODE_OAUTH_TEST_LEDGER") else {
            return;
        };
        for _ in 0..10 {
            update(
                Path::new(&path),
                "one",
                &priced_usage("gpt-5.5", None, Some(1), Some(2), None),
                Local::now(),
            )
            .unwrap();
        }
    }

    #[test]
    fn concurrent_processes_preserve_every_increment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.json");
        let executable = std::env::current_exe().unwrap();
        let mut children = Vec::new();
        for _ in 0..4 {
            children.push(
                jcode_env::command(&executable)
                    .args([
                        "--exact",
                        "provider_activity::oauth_usage::tests::process_writer_child",
                    ])
                    .env("JCODE_OAUTH_TEST_LEDGER", &path)
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap(),
            );
        }
        for mut child in children {
            assert!(child.wait().unwrap().success());
        }
        assert_eq!(load(&path).unwrap().accounts["one"].lifetime.requests, 40);
    }

    #[test]
    fn usage_reads_backup_without_repair_and_next_write_preserves_it() {
        let dir = tempfile::tempdir().unwrap();
        let now = Local::now();
        let usage = priced_usage("gpt-5.5", None, Some(50), Some(20), Some(10));
        for name in ["openai_oauth_usage.json", "anthropic_oauth_usage.json"] {
            let path = dir.path().join(name);
            let backup = path.with_extension("bak");
            update(&path, "one", &usage, now).unwrap();
            let good = std::fs::read(&path).unwrap();
            std::fs::rename(&path, &backup).unwrap();
            std::fs::write(&path, "broken").unwrap();

            let rows = summary(&load(&path).unwrap(), "one", now);
            assert!(rows[0].1.starts_with("50 in"));
            assert_eq!(std::fs::read(&path).unwrap(), b"broken");
            assert_eq!(std::fs::read(&backup).unwrap(), good);

            update(&path, "one", &usage, now).unwrap();
            let updated: Store = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(updated.accounts["one"].lifetime.input, 100);
            assert_eq!(std::fs::read(&backup).unwrap(), good);
        }
    }

    #[test]
    fn corrupt_ledger_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.json");
        std::fs::write(&path, "broken").unwrap();
        assert!(update(&path, "one", &Totals::default(), Local::now()).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "broken");
    }
}
