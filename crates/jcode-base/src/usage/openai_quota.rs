//! Local routing evidence, separate from both the last probe (which may have
//! failed) and the advisory startup header. Never serialize a provider report.
use super::{OpenAIUsageData, cache, disk_cache};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Observation {
    observed_unix_us: i64,
    // A successful recovery or explicit reset supersedes older evidence, even
    // when an earlier probe in a different process finishes writing later.
    reset_unix_ms: Option<u64>,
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

impl Observation {
    pub(super) fn cleared() -> Self {
        Self {
            observed_unix_us: chrono::Utc::now().timestamp_micros(),
            reset_unix_ms: None,
            last_read_unix_us: None,
        }
    }

    pub(super) fn from_probe(data: &OpenAIUsageData, started: Instant) -> Option<Self> {
        if data.last_error.is_some() {
            return None;
        }
        let reset_unix_ms = cache::openai_exhaustion_reset(data);
        if reset_unix_ms.is_none() {
            // A failed, empty, scoped-only or stale response is not recovery.
            if cache::openai_limit_enforced(data)
                || data.is_stale()
                || ![data.five_hour.as_ref(), data.seven_day.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|window| (0.0..=1.0).contains(&window.usage_ratio))
            {
                return None;
            }
        }
        Some(Self {
            observed_unix_us: started_unix_us(started),
            reset_unix_ms,
            last_read_unix_us: None,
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

pub(super) fn load() -> HashMap<String, Observation> {
    path().map_or_else(HashMap::new, |path| read(&path))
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
    let previous = entries.get(&key);
    let merged = observation.merge(previous);
    if previous != Some(&merged) {
        entries.insert(key, merged);
        if crate::storage::write_json_secret(&path, &entries).is_err() {
            // Keep the merged evidence in memory even when it cannot be shared.
            crate::logging::debug("Could not persist shared OpenAI quota observations");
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
