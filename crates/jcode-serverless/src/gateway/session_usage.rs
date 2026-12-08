//! Completed-turn telemetry. Only the executor can supply usage. The compact
//! records live outside tenant storage and status never parses transcript bodies.
use super::valid_session_id;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TurnUsage {
    pub model: String,
    pub tokens: Option<u64>,
    pub api_cost_usd: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionUsageSnapshot {
    pub tenant_id: String,
    pub session_id: String,
    /// Route for the most recently completed turn, not a billing attribution.
    pub provider: Option<String>,
    pub model: Option<String>,
    /// Cumulative measured tokens and API-equivalent cost for completed turns.
    /// A missing measurement anywhere in the session keeps that total unknown.
    pub tokens: Option<u64>,
    pub api_cost_usd: Option<f64>,
}

#[derive(Debug)]
pub(super) struct CompletedTurn {
    pub tenant: String,
    pub session: String,
    pub provider: String,
    pub count: usize,
    pub usage: Option<TurnUsage>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    count: usize,
    row: SessionUsageSnapshot,
}

pub(super) struct UsageRecords {
    dir: PathBuf,
    rows: BTreeMap<(String, String), Record>,
}
fn record_name(tenant: &str, session: &str) -> String {
    use sha2::{Digest, Sha256};
    // Both validated identifiers can be 128 bytes. A combined literal name
    // would exceed a filesystem component's 255-byte limit.
    format!("{:x}.json", Sha256::digest(format!("{tenant}:{session}")))
}

impl UsageRecords {
    pub(super) fn load(root: &Path) -> Self {
        let dir = root.join("gateway-session-usage");
        let mut rows = BTreeMap::new();
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if !entry.file_type().is_ok_and(|t| t.is_file())
                    || entry.path().extension().is_none_or(|e| e != "json")
                {
                    continue;
                }
                let Some(record) = fs::File::open(entry.path())
                    .ok()
                    .and_then(|f| serde_json::from_reader::<_, Record>(f).ok())
                else {
                    continue;
                };
                let row = &record.row;
                if valid_session_id(&row.tenant_id)
                    && valid_session_id(&row.session_id)
                    && entry.file_name().to_str()
                        == Some(&record_name(&row.tenant_id, &row.session_id))
                {
                    rows.insert((row.tenant_id.clone(), row.session_id.clone()), record);
                }
            }
        }
        Self { dir, rows }
    }
    pub(super) fn snapshot(&self) -> Vec<SessionUsageSnapshot> {
        self.rows.values().map(|r| r.row.clone()).collect()
    }
    pub(super) fn record(&mut self, turn: CompletedTurn) {
        if !valid_session_id(&turn.tenant) || !valid_session_id(&turn.session) {
            return;
        }
        let key = (turn.tenant.clone(), turn.session.clone());
        let previous = self.rows.get(&key);
        let (tokens, cost) = match previous {
            None if turn.count == 1 => (Some(0u64), Some(0.0)),
            Some(p) if p.count.checked_add(1) == Some(turn.count) => {
                (p.row.tokens, p.row.api_cost_usd)
            }
            _ => (None, None), // Legacy history or missing observations.
        };
        let usage = turn.usage.as_ref();
        let row = SessionUsageSnapshot {
            tenant_id: turn.tenant,
            session_id: turn.session,
            provider: Some(turn.provider).filter(|s| !s.is_empty()),
            model: usage.map(|u| u.model.clone()).filter(|s| !s.is_empty()),
            tokens: tokens
                .zip(usage.and_then(|u| u.tokens))
                .and_then(|(a, b)| a.checked_add(b)),
            api_cost_usd: cost
                .zip(usage.and_then(|u| u.api_cost_usd).filter(|n| *n >= 0.0))
                .map(|(a, b)| a + b)
                .filter(|n| n.is_finite()),
        };
        let record = Record {
            count: turn.count,
            row,
        };
        let persist = || -> anyhow::Result<()> {
            fs::create_dir_all(&self.dir)?;
            let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
            serde_json::to_writer(&mut file, &record)?;
            file.as_file().sync_all()?;
            file.persist(self.dir.join(record_name(&key.0, &key.1)))?;
            Ok(())
        };
        if let Err(e) = persist() {
            eprintln!("gateway session usage write failed: {e:#}");
        }
        self.rows.insert(key, record);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scoped_totals_survive_restart_and_missing_data_is_not_zero() {
        let dir = tempfile::tempdir().unwrap();
        let mut rows = UsageRecords::load(dir.path());
        let turn = |tenant: &str, count, tokens, api_cost_usd| CompletedTurn {
            tenant: tenant.into(),
            session: "same".into(),
            provider: "anthropic".into(),
            count,
            usage: Some(TurnUsage {
                model: "model".into(),
                tokens,
                api_cost_usd,
            }),
        };
        rows.record(turn("a", 1, Some(10), Some(0.1)));
        rows.record(turn("b", 1, Some(0), Some(0.0)));
        rows.record(turn("c", 2, Some(1), Some(0.1)));
        let mut restored = UsageRecords::load(dir.path());
        restored.record(turn("a", 2, Some(2), None));
        let rows = restored.snapshot();
        assert_eq!((rows[0].tokens, rows[0].api_cost_usd), (Some(12), None));
        assert_eq!((rows[1].tokens, rows[1].api_cost_usd), (Some(0), Some(0.0)));
        assert_eq!((rows[2].tokens, rows[2].api_cost_usd), (None, None));
    }
}
