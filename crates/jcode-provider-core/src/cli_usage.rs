//! Purpose: Keep the quota windows a provider CLI reported about its own login, in the account-usage shape.
//! Invariants: Only reported values are stored; one entry per CLI instance, replaced on each report.
//!
//! Quota windows a provider CLI reported about its own login.
//!
//! The Claude Code CLI signs in on its own, so its account is not a saved
//! jcode account and the daemon's OAuth usage poll never sees it. Its runtime
//! records each `rate_limit_event` here, and the daemon adds these entries to
//! its account-usage report. Only reported values are kept: no entry exists
//! until a CLI reported one.

use serde::{Deserialize, Serialize};
use std::sync::Mutex;

/// One quota window, in the `_jcode/account_usage` window shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliUsageWindow {
    pub id: String,
    /// `session`, `weekly` or `other`.
    pub kind: String,
    pub label: String,
    /// 0..=100.
    pub used_percent: f64,
    /// RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_duration_mins: Option<u32>,
}

/// One CLI login's last reported usage, in the `_jcode/account_usage`
/// account shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliAccountUsage {
    /// `anthropic` for Claude Code.
    pub provider: String,
    pub label: String,
    /// The CLI rejected a turn at a hard limit when this was reported.
    pub exhausted: bool,
    /// RFC 3339 time the CLI reported these values.
    pub checked_at: String,
    pub windows: Vec<CliUsageWindow>,
}

/// Last report per CLI login, keyed by the runtime's instance id.
#[derive(Default)]
pub struct CliUsageStore(Mutex<Vec<(String, CliAccountUsage)>>);

impl CliUsageStore {
    pub const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    /// Replace the report for `key`.
    pub fn record(&self, key: &str, usage: CliAccountUsage) {
        let mut entries = self.0.lock().unwrap_or_else(|p| p.into_inner());
        match entries.iter_mut().find(|(k, _)| k == key) {
            Some(entry) => entry.1 = usage,
            None => entries.push((key.to_string(), usage)),
        }
    }

    pub fn list(&self) -> Vec<CliAccountUsage> {
        let entries = self.0.lock().unwrap_or_else(|p| p.into_inner());
        entries.iter().map(|(_, usage)| usage.clone()).collect()
    }
}

static STORE: CliUsageStore = CliUsageStore::new();

/// Record a CLI's latest report for this process.
pub fn record_cli_account_usage(key: &str, usage: CliAccountUsage) {
    STORE.record(key, usage);
}

/// Every CLI login that reported usage in this process.
pub fn cli_account_usage() -> Vec<CliAccountUsage> {
    STORE.list()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(label: &str, percent: f64) -> CliAccountUsage {
        CliAccountUsage {
            provider: "anthropic".into(),
            label: label.into(),
            exhausted: false,
            checked_at: "2026-12-01T10:00:00Z".into(),
            windows: vec![CliUsageWindow {
                id: "five_hour".into(),
                kind: "session".into(),
                label: "5h".into(),
                used_percent: percent,
                resets_at: None,
                window_duration_mins: Some(300),
            }],
        }
    }

    #[test]
    fn store_is_empty_until_reported_and_keeps_the_latest_per_key() {
        let store = CliUsageStore::new();
        assert!(store.list().is_empty());
        store.record("default", usage("Claude Code", 10.0));
        store.record("work", usage("Claude Code (work)", 20.0));
        store.record("default", usage("Claude Code", 30.0));
        let list = store.list();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].windows[0].used_percent, 30.0);
        assert_eq!(list[1].label, "Claude Code (work)");
    }

    #[test]
    fn serializes_in_the_extension_account_shape() {
        let value = serde_json::to_value(usage("Claude Code", 35.0)).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "provider": "anthropic", "label": "Claude Code", "exhausted": false,
                "checkedAt": "2026-12-01T10:00:00Z",
                "windows": [{"id": "five_hour", "kind": "session", "label": "5h",
                    "usedPercent": 35.0, "windowDurationMins": 300}]
            })
        );
    }
}
