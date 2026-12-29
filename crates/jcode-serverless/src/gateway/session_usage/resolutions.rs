//! Operator-only annotations. Usage is written under a session lease (possibly
//! by a draining process). Never overwrite it to mark an incident as fixed.
use super::{SessionUsageSnapshot, preview, read_record, record_name, valid_session_id};
use crate::gateway::{now_unix_s, respond};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use tokio::net::TcpStream;

const FILE: &str = "gateway-error-resolutions.json";
const LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorResolution {
    pub at_unix_s: u64,
    pub fix: String,
}

// Keyed by an opaque occurrence, not error text, a timestamp or a global
// cutoff. A repeated error, even in the same second, starts open.
type Records = BTreeMap<String, ErrorResolution>;

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn valid_fix(fix: &str) -> bool {
    // Single line. Reject rather than silently clip or store a pasted key.
    fix.len() <= 160
        && preview(fix, 160).as_deref() == Some(fix)
        && !["bearer ", "token=", "api_key=", "api-key:"]
            .iter()
            .any(|needle| fix.to_ascii_lowercase().contains(needle))
}

fn load(root: &Path) -> Result<Records> {
    let path = root.join(FILE);
    let meta = match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Records::new()),
        other => other?,
    };
    ensure!(
        meta.is_file() && meta.len() <= LIMIT,
        "invalid resolution store"
    );
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "resolution store too large");
    let records: Records = serde_json::from_slice(&bytes)?;
    ensure!(
        records
            .iter()
            .all(|(id, r)| valid_id(id) && valid_fix(&r.fix)),
        "invalid resolution"
    );
    Ok(records)
}

/// If unreadable, leave telemetry available, but don't present incidents as
/// open or offer edits. All filesystem work is outside the live metrics lock.
pub(in crate::gateway) async fn annotate(
    root: PathBuf,
    projection: super::status::Projection,
    rows: &mut Vec<SessionUsageSnapshot>,
) -> Result<()> {
    let mut snapshot = std::mem::take(rows);
    *rows = tokio::task::spawn_blocking(move || {
        let records = load(&root);
        let dir = root.join("gateway-session-usage");
        projection.apply(&dir, &mut snapshot);
        for row in &mut snapshot {
            let Some(error) = &mut row.last_error else {
                continue;
            };
            error.resolution = None;
            let Ok(records) = &records else {
                error.occurrence_id.clear();
                continue;
            };
            if records.contains_key(&error.occurrence_id) {
                // Never trust even a cached resolution candidate without a
                // final on-disk occurrence check.
                let name = record_name(&row.tenant_id, &row.session_id);
                let Some(current) = read_record(&dir, &name).and_then(|r| r.row.last_error) else {
                    error.occurrence_id.clear();
                    continue;
                };
                *error = current;
                error.resolution = records.get(&error.occurrence_id).cloned();
            }
        }
        snapshot
    })
    .await?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    tenant_id: String,
    session_id: String,
    occurrence_id: String,
    action: Action,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Resolve(String),
    Reopen(ErrorResolution),
}

impl Update {
    fn valid(&self) -> bool {
        valid_session_id(&self.tenant_id)
            && valid_session_id(&self.session_id)
            && valid_id(&self.occurrence_id)
            && match &self.action {
                Action::Resolve(fix) => valid_fix(fix),
                Action::Reopen(expected) => valid_fix(&expected.fix),
            }
    }

    fn apply(self, root: &Path) -> Result<bool> {
        // Lock a stable inode, not the file replaced by atomic rename.
        let lock = fs::File::options()
            .create(true)
            .append(true)
            .open(root.join("gateway-error-resolutions.lock"))?;
        lock.lock()?;
        let name = record_name(&self.tenant_id, &self.session_id);
        let current = read_record(&root.join("gateway-session-usage"), &name)
            .and_then(|record| record.row.last_error);
        if current.is_none_or(|e| e.occurrence_id != self.occurrence_id) {
            return Ok(false);
        }
        let mut records = load(root)?;
        let existing = records.get(&self.occurrence_id);
        match self.action {
            Action::Resolve(fix) => {
                if let Some(previous) = existing {
                    return Ok(fix == previous.fix);
                }
                records.insert(
                    self.occurrence_id,
                    ErrorResolution {
                        at_unix_s: now_unix_s(),
                        fix,
                    },
                );
            }
            Action::Reopen(expected) => {
                if existing != Some(&expected) {
                    return Ok(false);
                }
                records.remove(&self.occurrence_id);
            }
        }
        let mut tmp = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer(&mut tmp, &records)?;
        ensure!(
            tmp.as_file().metadata()?.len() <= LIMIT,
            "resolution store full"
        );
        tmp.as_file().sync_all()?;
        tmp.persist(root.join(FILE))?;
        #[cfg(unix)]
        fs::File::open(root)?.sync_all()?;
        Ok(true)
    }
}

pub(in crate::gateway) async fn serve(
    stream: &mut TcpStream,
    root: PathBuf,
    body: &[u8],
) -> Result<()> {
    let update = match (body.len() <= 2048).then(|| serde_json::from_slice::<Update>(body)) {
        Some(Ok(update)) if update.valid() => update,
        _ => {
            return respond(
                stream,
                "400 Bad Request",
                "text/plain",
                b"invalid error resolution",
            )
            .await;
        }
    };
    match tokio::task::spawn_blocking(move || update.apply(&root)).await {
        Ok(Ok(true)) => respond(stream, "200 OK", "application/json", br#"{"ok":true}"#).await,
        Ok(Ok(false)) => {
            respond(
                stream,
                "409 Conflict",
                "text/plain",
                b"error or resolution changed; refresh first",
            )
            .await
        }
        _ => {
            respond(
                stream,
                "503 Service Unavailable",
                "text/plain",
                b"resolution store unavailable",
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests;
