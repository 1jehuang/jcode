//! Local routing evidence, separate from both the last probe (which may have
//! failed) and the advisory startup header. Never serialize a provider report.
use super::{CACHE_DURATION, OpenAIUsageData, cache, disk_cache};
use jcode_provider_core::{AccountQuota, QuotaObservation};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Observation {
    observed_unix_us: i64,
    // A successful recovery or explicit reset supersedes older evidence, even
    // when an earlier probe in a different process finishes writing later.
    reset_unix_ms: Option<u64>,
    // A missing denial was also written by older builds on cache invalidation.
    // Only a positive observation carries this marker, capped at first rollover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    headroom_until_unix_ms: Option<u64>,
    // Only denials need a separate watermark. Parallel failures can finish in
    // either order, but none may cross a subsequent successful probe or reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_read_unix_us: Option<i64>,
}

fn started_unix_us(started: Instant) -> i64 {
    chrono::Utc::now()
        .timestamp_micros()
        .saturating_sub(started.elapsed().as_micros().try_into().unwrap_or(i64::MAX))
}

pub(super) fn probe_quota(data: &OpenAIUsageData) -> AccountQuota {
    let reset = cache::openai_exhaustion_reset(data);
    if data.last_error.is_some() || (reset.is_none() && data.is_stale()) {
        return AccountQuota::Unknown;
    }
    AccountQuota::from_windows(
        cache::openai_limit_enforced(data),
        reset,
        data.five_hour.as_ref().map(|w| w.usage_ratio),
        data.seven_day.as_ref().map(|w| w.usage_ratio),
    )
}

impl Observation {
    pub(super) fn cleared() -> Self {
        Self {
            observed_unix_us: chrono::Utc::now().timestamp_micros(),
            ..Self::default()
        }
    }

    fn polling_deadline(self) -> u64 {
        self.observed_unix_us.max(0) as u64 / 1_000 + CACHE_DURATION.as_millis() as u64
    }

    pub(super) fn redeemed() -> Self {
        let mut observation = Self::cleared();
        observation.headroom_until_unix_ms = Some(observation.polling_deadline());
        observation
    }

    pub(super) fn from_probe(data: &OpenAIUsageData, started: Instant) -> Option<Self> {
        let mut observation = Self {
            observed_unix_us: started_unix_us(data.fetched_at.unwrap_or(started).min(started)),
            ..Self::default()
        };
        let until = || {
            let mut until = observation.polling_deadline();
            for reset in [data.five_hour.as_ref(), data.seven_day.as_ref()]
                .into_iter()
                .flatten()
                .filter_map(|window| window.resets_at.as_deref())
            {
                if let Ok(at) = chrono::DateTime::parse_from_rfc3339(reset) {
                    until = until.min(at.timestamp_millis().try_into().ok()?);
                }
            }
            (until > chrono::Utc::now().timestamp_millis() as u64).then_some(until)
        };
        match probe_quota(data) {
            AccountQuota::Unknown => return None,
            AccountQuota::Headroom => observation.headroom_until_unix_ms = Some(until()?),
            AccountQuota::Exhausted { reset_unix_ms } => {
                // An undated denial is partial evidence. Share only the
                // original polling interval, never shorten a known wall.
                observation.reset_unix_ms = Some(reset_unix_ms.or_else(until)?);
                observation.last_read_unix_us = reset_unix_ms.is_none().then_some(0);
            }
        }
        Some(observation)
    }

    pub(super) fn newer_than(self, report: &OpenAIUsageData) -> bool {
        report
            .fetched_at
            .is_some_and(|at| started_unix_us(at) < self.observed_unix_us)
    }

    pub(super) fn recovery_unix_ms(self) -> Option<u64> {
        let until = self.headroom_until_unix_ms?.min(self.polling_deadline());
        let now = chrono::Utc::now().timestamp_micros();
        (self.reset_unix_ms.is_none()
            && self.last_read_unix_us.is_none()
            && (1..=now).contains(&self.observed_unix_us)
            && (now / 1_000) < until as i64)
            .then_some((self.observed_unix_us / 1_000) as u64)
    }

    pub(super) fn routing_observation(self) -> Option<QuotaObservation> {
        if let Some(reset_unix_ms) = self.deadline() {
            return Some(QuotaObservation::Exhausted {
                observed_unix_ms: u64::try_from(self.observed_unix_us).ok()? / 1_000,
                reset_unix_ms,
            });
        }
        Some(QuotaObservation::Headroom {
            observed_unix_ms: self.recovery_unix_ms()?,
            valid_until_unix_ms: self.headroom_until_unix_ms?.min(self.polling_deadline()),
        })
    }

    pub(super) fn deadline(self) -> Option<u64> {
        let reset = self.reset_unix_ms?;
        let Ok(at) = i64::try_from(reset) else {
            // An out-of-range timestamp cannot establish a real quota deadline.
            return None;
        };
        (at > chrono::Utc::now().timestamp_millis()
            && chrono::DateTime::from_timestamp_millis(at).is_some())
        .then_some(reset)
    }

    pub(super) fn merge(self, previous: Option<&Self>) -> Self {
        let Some(&previous) = previous else {
            return self;
        };
        // Like AccountHealth, a recovery must be strictly newer. Handle
        // both a full usage response and a partial HTTP denial on a tie.
        if self.observed_unix_us == previous.observed_unix_us
            && self.reset_unix_ms.is_some()
            && previous.reset_unix_ms.is_none()
        {
            return self;
        }
        // A new observation from the usage endpoint replaces the entire
        // previous result. In contrast, an HTTP denial proves only one wall.
        let Some(read) = self.last_read_unix_us else {
            return if self.observed_unix_us > previous.observed_unix_us {
                self
            } else {
                previous
            };
        };
        let previous_read = previous
            .last_read_unix_us
            .unwrap_or(previous.observed_unix_us);
        if self.observed_unix_us <= previous_read {
            return previous;
        }
        if previous.observed_unix_us <= read {
            return self;
        }
        Self {
            observed_unix_us: self.observed_unix_us.max(previous.observed_unix_us),
            reset_unix_ms: self.reset_unix_ms.max(previous.reset_unix_ms),
            headroom_until_unix_ms: None,
            last_read_unix_us: Some(read.max(previous_read)),
        }
    }
}

pub(super) fn saved_key(key: &str) -> bool {
    key.strip_prefix("label:")
        .is_some_and(|label| !label.trim().is_empty() && label != "default" && !label.contains(':'))
}

fn path() -> Option<PathBuf> {
    let Ok(root) = crate::storage::jcode_dir() else {
        crate::logging::debug("OpenAI quota cache directory unavailable, using local observations");
        return None;
    };
    Some(root.join("openai_quota.json"))
}

fn read(path: &Path) -> HashMap<String, Observation> {
    // Shared evidence is optional. Never log its contents, account labels or paths.
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return HashMap::new(),
        Err(_) => {
            crate::logging::debug("Could not read shared OpenAI quota observations");
            return HashMap::new();
        }
    };
    let Ok(mut entries) = serde_json::from_slice::<HashMap<String, Observation>>(&bytes) else {
        crate::logging::debug("Ignoring malformed OpenAI quota cache");
        return HashMap::new();
    };
    let now = chrono::Utc::now().timestamp_micros();
    entries.retain(|key, entry| saved_key(key) && (1..=now).contains(&entry.observed_unix_us));
    entries
}

const HEADROOM_FILE: &str = "openai_headroom_v1.json";
type Entries = HashMap<String, Observation>;

// Older pollers rewrite the entire map, dropping unknown fields even on
// untouched accounts. Their null reset can neither establish nor re-date
// headroom. Preserve only the original positive receipts. An explicit wall,
// missing account or malformed map must retire a receipt, not just hide it
// until the next old writer. Both files use the original map's writer lock.
fn read_receipts(path: &Path, entries: &Entries) -> Entries {
    let mut receipts = read(&path.with_file_name(HEADROOM_FILE));
    let before = receipts.len();
    receipts.retain(|key, receipt| {
        receipt.recovery_unix_ms().is_some()
            && entries.get(key).is_some_and(|row| {
                row == receipt
                    || (row.reset_unix_ms.is_none()
                        && row.last_read_unix_us.is_none()
                        && row.headroom_until_unix_ms.is_none()
                        && receipt.observed_unix_us <= row.observed_unix_us)
            })
    });
    if receipts.len() != before {
        save_receipts(path, &receipts);
    }
    receipts
}

fn save_receipts(path: &Path, receipts: &Entries) {
    if crate::storage::write_json_secret(&path.with_file_name(HEADROOM_FILE), receipts).is_err() {
        crate::logging::debug("Could not preserve mixed-version OpenAI quota receipts");
    }
}

pub(super) fn load() -> Entries {
    let Some(path) = path() else {
        return Entries::new();
    };
    if !path.with_file_name(HEADROOM_FILE).exists() {
        return read(&path);
    }
    let Ok(_lock) = disk_cache::map_lock(&path) else {
        return read(&path);
    };
    let mut entries = read(&path);
    entries.extend(read_receipts(&path, &entries));
    entries
}

pub(super) fn persist(
    key: String,
    observation: Observation,
    generation: Option<u64>,
) -> Observation {
    if !saved_key(&key) {
        return observation;
    }
    let Some(path) = path() else {
        return observation;
    };
    let Ok(_lock) = disk_cache::map_lock(&path) else {
        crate::logging::debug("Could not lock the OpenAI quota cache, keeping local observation");
        return observation;
    };
    if generation.is_some_and(|generation| generation != cache::openai_usage_generation()) {
        return observation;
    }
    let mut entries = read(&path);
    let mut receipts = read_receipts(&path, &entries);
    // Compare against the proof, not the time of a later neutral rewrite.
    // Don't move the v1 timestamp backwards for unrelated accounts.
    let previous = receipts.get(&key).or_else(|| entries.get(&key));
    let merged = observation.merge(previous);
    if previous != Some(&merged) {
        let positive = merged.recovery_unix_ms().is_some();
        if !positive && receipts.remove(&key).is_some() {
            // Revoke before publishing a clearing row, including on a crash.
            save_receipts(&path, &receipts);
        }
        entries.insert(key.clone(), merged);
        if crate::storage::write_json_secret(&path, &entries).is_err() {
            // Keep the merged evidence in memory even when it cannot be shared.
            crate::logging::debug("Could not persist shared OpenAI quota observations");
        } else if positive {
            receipts.insert(key, merged);
            save_receipts(&path, &receipts);
        }
    }
    merged
}

/// Record a confirmed ordinary OAuth quota denial with a provider-validated
/// deadline. This never manufactures UI ratios, backoff, or a successful probe.
pub fn record_openai_quota_denial(label: &str, reset_unix_ms: u64, request_started: Instant) {
    let key = format!("label:{}", label.trim());
    let denial = Observation {
        observed_unix_us: started_unix_us(request_started),
        reset_unix_ms: Some(reset_unix_ms),
        last_read_unix_us: Some(0),
        ..Observation::default()
    };
    if !saved_key(&key) || denial.deadline().is_none() {
        return;
    }
    let generation = cache::openai_usage_generation();
    let denial = {
        let Ok(cache) = cache::openai_usage_cache().lock() else {
            return;
        };
        let previous = cache.observations.get(&key);
        let merged = denial.merge(previous);
        if previous == Some(&merged) {
            return;
        }
        merged
    };
    let shared = persist(key.clone(), denial, Some(generation));
    if let Ok(mut cache) = cache::openai_usage_cache().lock()
        && generation == cache::openai_usage_generation()
    {
        cache.apply_shared(key, shared);
    }
}
