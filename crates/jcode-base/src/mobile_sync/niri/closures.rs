//! Only report a close we saw locally. Missing layout is not a close: a tab
//! can become ambiguous, float, reconnect or keep running after transport EOF.

use super::Placement;
use crate::session::{self, SessionStatus, resume_cache::SessionFingerprint};
use crate::storage;
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, TimeDelta, Utc};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::num::NonZeroU64;
use std::path::Path;
use std::time::Duration;

#[cfg(test)]
#[path = "closure_tests.rs"]
mod tests;

const SETTLE: Duration = Duration::from_secs(60);
const RETRY: Duration = Duration::from_secs(10 * 60);

/// Owned by one reporter lease and one account generation, never persisted.
#[derive(Default)]
pub(super) struct Tracker(BTreeMap<String, Watch>);

struct Watch {
    seen: DateTime<Utc>,
    sole_client: Option<u32>,
    missing_since: Option<DateTime<Utc>>,
    confirmed: Option<Confirmation>,
}

struct Confirmation {
    at: DateTime<Utc>,
    version: SessionFingerprint,
    transport: Option<DateTime<Utc>>,
}

impl Tracker {
    pub(super) fn observe(
        &mut self,
        sessions: &mut Vec<Placement>,
        clients: &[(u32, String)],
        now: DateTime<Utc>,
    ) {
        // A registered client (including one with no Niri match) always
        // cancels a pending close. Only a real tiled placement can re-arm it.
        self.0.retain(|id, watch| {
            if clients.iter().any(|(_, current)| current == id) {
                return false;
            }
            // An in-place switch keeps the client alive. Do not infer one
            // later if the old client disappeared and its PID was reused.
            if watch.missing_since.is_none() {
                watch.sole_client = watch
                    .sole_client
                    .filter(|pid| clients.iter().any(|(p, _)| p == pid));
            }
            let missing = watch.missing_since.get_or_insert(now);
            let (since, limit) = match &watch.confirmed {
                Some(claim) => (claim.at, RETRY),
                // Allow the server's 30s idle reconnect grace and a late save.
                None => (watch.seen, SETTLE),
            };
            *missing <= now && (now - since).to_std().is_ok_and(|age| age <= limit)
        });
        for position in sessions.iter().filter(|p| p.layout.is_some()) {
            let id = &position.session_id;
            let mut mapped = clients.iter().filter(|(_, current)| current == id);
            let Some(&(pid, _)) = mapped.next() else {
                continue;
            };
            self.0.insert(
                id.clone(),
                Watch {
                    seen: now,
                    sole_client: mapped.next().is_none().then_some(pid),
                    missing_since: None,
                    confirmed: None,
                },
            );
        }
        // Require two separate successful scans without the client. Never
        // scan old closures or read session files on steady-state refreshes.
        let due: Vec<_> = self
            .0
            .iter()
            .filter_map(|(id, watch)| {
                if now - watch.missing_since? < TimeDelta::seconds(5) {
                    return None;
                }
                Some((id.clone(), watch.sole_client))
            })
            .collect();
        if due.is_empty() {
            return;
        }
        let Ok(registry) = checked_registry() else {
            return;
        };
        let transport = session::recent_window_closures(SETTLE + RETRY);
        for (id, sole_client) in due {
            if registry.values().any(|current| current == &id) {
                self.0.remove(&id);
                continue;
            }
            // /resume and /clear can close the source without closing its
            // transport. Require a one-to-one move to another tiled session.
            let switched = sole_client.is_some_and(|pid| {
                registry
                    .get(&pid)
                    .and_then(|current| self.0.get(current))
                    .is_some_and(|other| {
                        other.missing_since.is_none() && other.sole_client == Some(pid)
                    })
            });
            let Some(watch) = self.0.get_mut(&id) else {
                continue;
            };
            match watch.confirm(&id, now, transport.get(&id).copied(), switched) {
                Ok(Some(at)) => sessions.push(Placement {
                    session_id: id,
                    layout: None,
                    window_closed_at_ms: Some(at),
                }),
                Ok(None) => {
                    self.0.remove(&id);
                }
                Err(_) => {} // Incomplete evidence. Try again on a later scan.
            }
        }
    }

    pub(super) fn accepted(&mut self, batch: &[Placement]) {
        for event in batch.iter().filter(|p| p.window_closed_at_ms.is_some()) {
            self.0.remove(&event.session_id);
        }
    }
}

impl Watch {
    fn confirm(
        &mut self,
        id: &str,
        now: DateTime<Utc>,
        transport: Option<DateTime<Utc>>,
        switched: bool,
    ) -> Result<Option<NonZeroU64>> {
        let home = storage::jcode_dir()?;
        let active = home.join("active_pids").join(id).try_exists()?;
        if home.join("streaming_pids").join(id).try_exists()?
            || home
                .join("reload-sessions")
                .join(format!("{id}.json"))
                .try_exists()?
            || (active && self.confirmed.is_some())
        {
            return Ok(None);
        }
        ensure!(!active); // May still be in disconnect grace.
        let path = session::session_path(id)?;
        let at = if let Some(claim) = &self.confirmed {
            // A reattach clears the EOF marker even if it never writes a
            // transcript. Never re-stamp a retry or reuse a changed snapshot.
            if claim.transport != transport
                || SessionFingerprint::read(&path).as_ref() != Some(&claim.version)
            {
                return Ok(None);
            }
            claim.at
        } else {
            ensure!(transport.is_some() || switched);
            let after = transport.unwrap_or(self.seen);
            ensure!((self.seen..=now).contains(&after));
            let version = SessionFingerprint::read(&path).context("missing session")?;
            let saved = latest_status(&path, id)?;
            ensure!((after..=now).contains(&saved.updated_at));
            ensure!(SessionFingerprint::read(&path).as_ref() == Some(&version));
            if saved.status != SessionStatus::Closed {
                return Ok(None);
            }
            // EOF may precede a final live heartbeat during disconnect grace.
            // Use the first confirmed close, not EOF or transcript activity.
            self.confirmed = Some(Confirmation {
                at: now,
                version,
                transport,
            });
            now
        };
        Ok(NonZeroU64::new(at.timestamp_millis().try_into()?))
    }
}

/// The layout reader intentionally skips broken individual client markers.
/// That best effort is not proof of absence. Recheck *all* live registrations
/// before a close, including undetectable executables or missing ancestry.
fn checked_registry() -> Result<BTreeMap<u32, String>> {
    let reload = storage::runtime_dir().join("jcode.reload");
    if reload.try_exists()? {
        ensure!(reload.metadata()?.modified()?.elapsed()? > Duration::from_secs(30));
    }
    let mut live = BTreeMap::new();
    for entry in fs::read_dir(storage::jcode_dir()?.join("client_sessions"))? {
        let entry = entry?;
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if Path::new(&format!("/proc/{pid}")).try_exists()? {
            let id = fs::read_to_string(entry.path())?;
            ensure!(super::super::valid_session_id(id.trim()));
            live.insert(pid, id.trim().to_owned());
        }
    }
    Ok(live)
}

#[derive(Deserialize)]
struct Status {
    id: Option<String>,
    updated_at: DateTime<Utc>,
    status: SessionStatus,
}

/// Session::load_startup_stub also accepts reload handoffs and skips torn
/// journal lines. Neither is safe as positive evidence of a durable close.
/// Deserialize only status metadata and reject incomplete or changing reads.
fn latest_status(path: &Path, id: &str) -> Result<Status> {
    #[derive(Deserialize)]
    struct Entry {
        meta: Status,
    }
    let mut current: Status = serde_json::from_slice(&fs::read(path)?)?;
    ensure!(current.id.as_deref() == Some(id));
    let journal = session::session_journal_path_from_snapshot(path);
    if journal.try_exists()? {
        let bytes = fs::read(journal)?;
        ensure!(bytes.ends_with(b"\n"));
        for line in bytes.split(|&b| b == b'\n').filter(|line| !line.is_empty()) {
            let entry: Entry = serde_json::from_slice(line)?;
            ensure!(entry.meta.updated_at >= current.updated_at);
            current = entry.meta;
        }
    }
    Ok(current)
}
