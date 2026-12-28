//! Admin-only, append-only per-session turn ledger. One JSON line per turn
//! records the model the client asked for, the model that actually served it,
//! the account, client identity, and the outcome, so operators can answer
//! "which model ran this turn, and why" after the fact. Lives outside tenant
//! storage and never holds prompts, responses, or credentials.
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

/// Per-session ledger cap. Older sessions this chatty are rare; once full,
/// further turns are only in the journal (oplog).
const MAX_LEDGER_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TurnLogEntry {
    pub at_unix_s: u64,
    pub provider: String,
    /// Model the client requested in its route, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_model: Option<String>,
    /// Model the executor reports actually served the turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub served_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub served_account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_os: Option<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    pub latency_ms: u64,
}

fn ledger_path(root: &Path, tenant: &str, session: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    root.join("gateway-turn-log").join(format!(
        "{:x}.jsonl",
        Sha256::digest(format!("{tenant}:{session}"))
    ))
}

pub(super) fn append(root: &Path, tenant: &str, session: &str, entry: &TurnLogEntry) {
    let path = ledger_path(root, tenant, session);
    let line = match serde_json::to_string(entry) {
        Ok(line) => line,
        Err(_) => return,
    };
    let line = jcode_provider_metadata::redact_key_tokens(&line);
    super::oplog::log(format!("gateway turn {tenant}/{session}: {line}"));
    if let Some(parent) = path.parent()
        && fs::create_dir_all(parent).is_err()
    {
        return;
    }
    if fs::metadata(&path).is_ok_and(|m| m.len() >= MAX_LEDGER_BYTES) {
        return;
    }
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        drop(writeln!(file, "{line}"));
    }
}

pub(super) fn read(root: &Path, tenant: &str, session: &str) -> Vec<TurnLogEntry> {
    fs::read_to_string(ledger_path(root, tenant, session))
        .map(|raw| {
            raw.lines()
                .filter_map(|line| {
                    serde_json::from_str(&jcode_provider_metadata::redact_key_tokens(line)).ok()
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_user_supplied_turn_fields_on_write_and_legacy_read() {
        let dir = tempfile::tempdir().unwrap();
        let key = "hf_0123456789abcdefghijklmnop";
        let entry = TurnLogEntry {
            requested_model: Some(key.into()),
            error: Some(format!("failed: {key}")),
            ..Default::default()
        };
        let path = ledger_path(dir.path(), "t", "s");
        append(dir.path(), "t", "s", &entry);
        let saved = fs::read_to_string(&path).unwrap();
        assert!(!saved.contains(key));
        fs::write(&path, serde_json::to_vec(&entry).unwrap()).unwrap();
        let rows = read(dir.path(), "t", "s");
        assert_eq!(rows[0].requested_model.as_deref(), Some("hf_[redacted]"));
        assert_eq!(rows[0].error.as_deref(), Some("failed: hf_[redacted]"));
    }

    #[test]
    fn ledger_round_trips_per_session() {
        let dir = tempfile::tempdir().unwrap();
        let entry = TurnLogEntry {
            at_unix_s: 7,
            provider: "openai".into(),
            requested_model: Some("gpt-6.1-sol".into()),
            served_model: Some("gpt-5.6-terra".into()),
            status: "200 OK".into(),
            ..Default::default()
        };
        append(dir.path(), "t", "s", &entry);
        append(dir.path(), "t", "s", &entry);
        assert_eq!(read(dir.path(), "t", "s"), vec![entry.clone(), entry]);
        assert!(read(dir.path(), "t", "other").is_empty());
    }
}
