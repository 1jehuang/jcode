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
    // Denials remember the previous read. An explicit invalidation sets the
    // watermark to its own time, unlike a legacy null (no watermark). Both
    // fields survive an older writer's round trip through its v1 schema.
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
        let now = chrono::Utc::now().timestamp_micros();
        Self {
            observed_unix_us: now,
            last_read_unix_us: Some(now),
            ..Self::default()
        }
    }

    fn legacy_null(self) -> bool {
        self.reset_unix_ms.is_none()
            && self.headroom_until_unix_ms.is_none()
            && self.last_read_unix_us.is_none()
    }

    fn polling_deadline(self) -> u64 {
        self.observed_unix_us.max(0) as u64 / 1_000 + CACHE_DURATION.as_millis() as u64
    }

    pub(super) fn redeemed() -> Self {
        let mut observation = Self {
            observed_unix_us: chrono::Utc::now().timestamp_micros(),
            ..Self::default()
        };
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
                    let Ok(reset) = u64::try_from(at.timestamp_millis()) else {
                        return None;
                    };
                    until = until.min(reset);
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
            let Ok(observed) = u64::try_from(self.observed_unix_us) else {
                return None;
            };
            return Some(QuotaObservation::Exhausted {
                observed_unix_ms: observed / 1_000,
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
        // An untyped row is neither a recovery nor an explicit invalidation.
        if self.legacy_null() {
            return previous;
        }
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
        let Some(read) = self
            .last_read_unix_us
            .filter(|_| self.reset_unix_ms.is_some())
        else {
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

const RECEIPTS_FILE: &str = "openai_quota_receipts_v1.json";
type Entries = HashMap<String, Observation>;

// Older pollers rewrite the entire map, dropping unknown fields even on
// untouched accounts. An untyped null can neither re-date a probe nor erase
// an enforced limit. Only overlay a live receipt on such a row. Never revive
// a missing label or override a typed row, including explicit invalidations.
// Always called under the original map's lock, including when an old client's
// newly observed wall needs to retire a previous proof before the next poll.
fn read_receipts(path: &Path, entries: &Entries) -> Entries {
    let previous = read(&path.with_file_name(RECEIPTS_FILE));
    let mut receipts = Entries::new();
    for (key, row) in entries {
        let receipt = if row.legacy_null() {
            let Some(saved) = previous
                .get(key)
                .filter(|s| s.observed_unix_us <= row.observed_unix_us)
            else {
                continue;
            };
            saved
        } else {
            row
        };
        if receipt.routing_observation().is_some() {
            receipts.insert(key.clone(), *receipt);
        }
    }
    if receipts != previous {
        save_receipts(path, &receipts);
    }
    receipts
}

fn save_receipts(path: &Path, receipts: &Entries) {
    if crate::storage::write_json_secret(&path.with_file_name(RECEIPTS_FILE), receipts).is_err() {
        crate::logging::debug("Could not preserve mixed-version OpenAI quota receipts");
    }
}

pub(super) fn load() -> Entries {
    let Some(path) = path() else {
        return Entries::new();
    };
    if !path.exists() && !path.with_file_name(RECEIPTS_FILE).exists() {
        return Entries::new();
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
        let live = merged.routing_observation().is_some();
        if !live && receipts.remove(&key).is_some() {
            // Revoke before publishing a clearing row, including on a crash.
            save_receipts(&path, &receipts);
        }
        entries.insert(key.clone(), merged);
        if crate::storage::write_json_secret(&path, &entries).is_err() {
            // Keep the merged evidence in memory even when it cannot be shared.
            crate::logging::debug("Could not persist shared OpenAI quota observations");
        } else if live {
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
