//! A bounded per-tenant diagnostic side file. Never put UI state under
//! `sessions/`: a JSON file there would count as a successful first reply.
use super::{ClientView, Header, MAX_ACTIONS, Report};
use crate::{TenantId, TenantStore, gateway::now_unix_s};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{io::Read, path::Path};

const FILE: &str = "client-views.json";
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_SESSIONS: usize = 48;
const MAX_WRITERS: usize = 8;

#[derive(Default, Serialize, Deserialize)]
struct Entry {
    session: String,
    view: ClientView,
    // Most recent attachments' (nonce, frame revision, action count).
    cursors: Vec<(u64, u64, u64)>,
}

fn entries<T: serde::de::DeserializeOwned>(store: &TenantStore) -> Result<Vec<T>> {
    let file = match store.scoped_reader(FILE) {
        Ok(file) => file,
        Err(err)
            if err
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(vec![]);
        }
        Err(err) => return Err(err),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_FILE_BYTES,
        "oversized client views"
    );
    Ok(serde_json::from_slice(&bytes)?)
}

pub(in crate::gateway) fn load(
    root: &Path,
    tenant: &str,
    session: &str,
) -> Result<Option<ClientView>> {
    let store = TenantStore::for_tenant(root, TenantId::remote(tenant)?)?;
    Ok(entries::<Entry>(&store)?
        .into_iter()
        .find(|entry| entry.session == session)
        .map(|e| e.view))
}

/// An established tenant no longer generates onboarding events. Its newly
/// opened windows can still be viewed before the first submission. Only read
/// identifiers and timestamps for the index, never copy the action log there.
pub(in crate::gateway) fn index(root: &Path, tenant: &str) -> Result<Vec<(String, u64)>> {
    #[derive(Deserialize)]
    struct Stamp {
        updated_at_unix_s: u64,
    }
    #[derive(Deserialize)]
    struct Row {
        session: String,
        view: Stamp,
    }
    let store = TenantStore::for_tenant(root, TenantId::remote(tenant)?)?;
    Ok(entries::<Row>(&store)?
        .into_iter()
        .filter(|row| crate::gateway::valid_session_id(&row.session))
        .map(|row| (row.session, row.view.updated_at_unix_s))
        .collect())
}

/// Return true once, when the viewer can first open this session. The same
/// file lock is used by all gateway generations during a rolling upgrade.
pub(in crate::gateway) fn record(
    store: &TenantStore,
    session: &str,
    report: Report,
) -> Result<bool> {
    let lock = store.scoped_lock_file("client-views.lock")?;
    lock.lock()?;
    let mut rows = entries::<Entry>(store)?;
    let index = rows.iter().position(|entry| entry.session == session);
    let mut entry = match index {
        Some(i) => rows.remove(i),
        None => Entry {
            session: session.into(),
            ..Default::default()
        },
    };
    let mut seen = 0;
    if let Some(i) = entry
        .cursors
        .iter()
        .position(|&(writer, _, _)| writer == report.writer)
    {
        let (_, revision, count) = entry.cursors.remove(i);
        if revision >= report.revision {
            return Ok(false);
        }
        seen = count;
    }
    let total = report.skipped.saturating_add(report.actions.len() as u64);
    ensure!(total >= seen, "client actions went backwards");
    entry.cursors.push((report.writer, report.revision, total));
    if entry.cursors.len() > MAX_WRITERS {
        entry.cursors.remove(0);
    }
    let view = &mut entry.view;
    view.updated_at_unix_s = now_unix_s();
    view.header_seen |= report.header_seen || report.frame.header == Header::Visible;
    view.frame = report.frame;
    view.truncated |= report.skipped > seen;
    let offset = seen.saturating_sub(report.skipped) as usize;
    view.actions.extend_from_slice(&report.actions[offset..]);
    if view.actions.len() > MAX_ACTIONS {
        view.truncated = true;
        view.actions.drain(..view.actions.len() - MAX_ACTIONS);
    }
    rows.push(entry);
    if rows.len() > MAX_SESSIONS {
        rows.remove(0);
    }
    let bytes = serde_json::to_vec(&rows)?;
    ensure!(
        bytes.len() as u64 <= MAX_FILE_BYTES,
        "oversized client views"
    );
    store.replace_scoped(FILE, &bytes)?;
    Ok(index.is_none())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::client_view::{Action, Event, Frame};
    fn report(writer: u64, revision: u64, count: usize) -> Report {
        Report {
            writer,
            revision,
            frame: Frame {
                cols: 80,
                rows: 24,
                ..Default::default()
            },
            header_seen: false,
            skipped: 0,
            actions: vec![
                Event {
                    at_unix_s: 1,
                    action: Action::ModelSelected
                };
                count
            ],
        }
    }

    #[test]
    fn idle_display_is_discoverable_without_faking_a_turn_or_duplicating_a_chat() {
        let root = tempfile::tempdir().unwrap();
        let store =
            TenantStore::for_tenant(root.path(), TenantId::remote("alpha").unwrap()).unwrap();
        let list = || crate::gateway::session_index::saved_sessions(root.path());
        record(&store, "idle", report(1, 1, 2)).unwrap();
        let rows = list();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session_id, "idle");
        assert_eq!(rows[0].turns, 0);
        assert!(rows[0].preview.is_empty());
        assert!(!store.sessions_dir().exists());
        std::fs::create_dir_all(store.sessions_dir()).unwrap();
        std::fs::write(
            store.sessions_dir().join("idle.json"),
            r#"{"turns":[{"prompt":"hello"}]}"#,
        )
        .unwrap();
        record(&store, "later", report(2, 1, 1)).unwrap();
        let rows = list();
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .any(|row| row.session_id == "idle" && row.title == "hello" && row.turns == 1)
        );
        assert!(
            rows.iter()
                .any(|row| row.session_id == "later" && row.turns == 0)
        );
        std::fs::write(store.root().join(FILE), "bad index").unwrap();
        assert_eq!(list().len(), 1);
    }

    #[test]
    fn reconnection_and_retries_keep_real_duplicates_but_not_replayed_frames() {
        let root = tempfile::tempdir().unwrap();
        let store =
            TenantStore::for_tenant(root.path(), TenantId::remote("alpha").unwrap()).unwrap();
        let mut first = report(1, 1, 1);
        first.frame.header = Header::Visible;
        assert!(record(&store, "chat", first.clone()).unwrap());
        for next in [report(2, 1, 1), report(1, 3, 2), first, report(1, 3, 2)] {
            assert!(!record(&store, "chat", next).unwrap());
        }
        let v = load(root.path(), "alpha", "chat").unwrap().unwrap();
        assert_eq!(v.actions.len(), 3);
        assert!(v.header_seen && !v.truncated);
        assert_eq!(v.frame.header, Header::Hidden);
        assert!(load(root.path(), "beta", "chat").unwrap().is_none());
        assert!(load(root.path(), "alpha", "another").unwrap().is_none());
        assert!(!store.sessions_dir().exists());
        let mut overflow = report(1, 4, MAX_ACTIONS);
        overflow.skipped = 8;
        record(&store, "chat", overflow).unwrap();
        let v = load(root.path(), "alpha", "chat").unwrap().unwrap();
        assert!(v.truncated);
        assert_eq!(v.actions.len(), MAX_ACTIONS);
    }
}
