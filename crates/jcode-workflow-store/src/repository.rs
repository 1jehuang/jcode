//! Purpose: Persist workflow transitions and outbox events together while fencing expired, replaced and cancelled claims.
//! Invariants: SQLite transactions commit state and event together; version 1 files migrate to version 2 in one transaction and other schemas are refused; cancellation keeps the claim token only for observation; private files reject final symlinks; callers must protect parent directories and provide a trusted clock.
//! Outbound module/file tree:
//! crates/jcode-workflow-store/src/repository.rs
//! ├── crates/jcode-workflow-store/src/lib.rs
//! ├── crates/jcode-workflow-types/src/lib.rs
//! ├── external: anyhow [runtime]
//! ├── external: chrono [runtime]
//! ├── external: libc [runtime]
//! ├── external: rusqlite [runtime]
//! ├── external: std [runtime]
//! └── external: uuid [runtime]
//! Inbound consuming file tree:
//! crates/jcode-workflow-store/src/repository.rs
//! ├── crates/jcode-workflow-store/src/effects.rs
//! ├── crates/jcode-workflow-store/src/lib.rs
//! ├── crates/jcode-workflow-store/src/recovery_tests.rs
//! ├── crates/jcode-workflow-store/src/runtime.rs
//! ├── crates/jcode-workflow-store/src/runtime_tests.rs
//! └── crates/jcode-workflow-store/src/tests.rs
use super::*;
use anyhow::{Context, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::{path::Path, time::Duration};
use types::{AttemptId, Cancellation, EventId, WorkflowEvent, WorkflowState};
use uuid::Uuid;

const APPLICATION_ID: i64 = 0x4a574446;
const SCHEMA: &str = "
CREATE TABLE workflows(tenant TEXT NOT NULL, owner TEXT NOT NULL, id TEXT NOT NULL,
 revision INTEGER NOT NULL, record TEXT NOT NULL, token TEXT, expires INTEGER,
 PRIMARY KEY(tenant,owner,id));
CREATE TABLE events(seq INTEGER PRIMARY KEY AUTOINCREMENT, tenant TEXT NOT NULL,
 owner TEXT NOT NULL, id TEXT NOT NULL UNIQUE, event TEXT NOT NULL, ack INTEGER NOT NULL DEFAULT 0);
CREATE TABLE effects(tenant TEXT NOT NULL,owner TEXT NOT NULL,workflow TEXT NOT NULL,
 id TEXT NOT NULL, idem TEXT NOT NULL,intent TEXT NOT NULL,status TEXT NOT NULL,
 generation INTEGER NOT NULL, attempt TEXT NOT NULL,
 outcome TEXT, PRIMARY KEY(tenant,owner,id), UNIQUE(tenant,owner,idem));
PRAGMA application_id=1247233094;
PRAGMA user_version=1;";
// v2 adds worker registration, claim holder and the result-committed effect outbox.
const MIGRATE_V2: &str = "
ALTER TABLE workflows ADD COLUMN worker TEXT;
ALTER TABLE effects ADD COLUMN outbox INTEGER NOT NULL DEFAULT 0;
CREATE TABLE workers(tenant TEXT NOT NULL, owner TEXT NOT NULL, id TEXT NOT NULL,
 registered INTEGER NOT NULL, PRIMARY KEY(tenant,owner,id));
PRAGMA user_version=2;";

pub struct WorkflowStore {
    pub(super) conn: Connection,
}
impl WorkflowStore {
    /// Opens only the explicit private file. Existing unrelated databases are refused.
    /// Caller must protect the parent directory and reject untrusted/symlink paths.
    pub fn open(path: &Path) -> Result<Self> {
        ensure!(
            path != Path::new(":memory:") && path.file_name().is_some(),
            "explicit file required"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .or_else(|e| {
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        Ok(std::fs::OpenOptions::new()
                            .read(true)
                            .write(true)
                            .custom_flags(libc::O_NOFOLLOW)
                            .open(path)?)
                    } else {
                        Err(e)
                    }
                })?;
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                std::fs::symlink_metadata(path)?.file_type().is_file(),
                "regular private file required"
            );
            ensure!(
                std::fs::metadata(path)?.permissions().mode() & 0o077 == 0,
                "database must be private"
            );
        }
        let mut conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
                | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::from_secs(2))?;
        conn.execute_batch("PRAGMA synchronous=FULL;")?;
        {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let app: i64 = tx.query_row("PRAGMA application_id", [], |r| r.get(0))?;
            let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            let count: i64 = tx.query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
                [],
                |r| r.get(0),
            )?;
            let fresh = app == 0 && version == 0 && count == 0;
            if fresh {
                tx.execute_batch(SCHEMA)?;
            } else {
                ensure!(
                    app == APPLICATION_ID && (version == 1 || version == 2),
                    "unrecognized or unsupported workflow database"
                );
            }
            if fresh || version == 1 {
                tx.execute_batch(MIGRATE_V2)?;
            }
            tx.commit()?;
        }
        let integrity: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
        ensure!(integrity == "ok", "database integrity failed");
        let mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        ensure!(mode.eq_ignore_ascii_case("wal"), "WAL unavailable");
        conn.execute_batch("PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;")?;
        // Preparing all required columns fails closed on a damaged/incomplete schema.
        conn.prepare("SELECT revision,record,token,expires,worker FROM workflows LIMIT 0")?;
        conn.prepare("SELECT seq,tenant,owner,id,event,ack FROM events LIMIT 0")?;
        conn.prepare("SELECT tenant,owner,workflow,id,idem,intent,status,outcome,generation,attempt,outbox FROM effects LIMIT 0")?;
        conn.prepare("SELECT tenant,owner,id,registered FROM workers LIMIT 0")?;
        Ok(Self { conn })
    }
    pub fn get(&self, scope: &Scope, id: &str) -> Result<Snapshot> {
        load(&self.conn, scope, id)
    }
    pub fn create(
        &mut self,
        scope: &Scope,
        record: WorkflowRecord,
        now: DateTime<Utc>,
    ) -> Result<Snapshot> {
        validate(&record)?;
        ensure!(
            record.state == WorkflowState::Proposed
                && record.generation == 0
                && record.cancellation.is_none(),
            "initial record required"
        );
        let snapshot = Snapshot {
            record,
            revision: 0,
        };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO workflows(tenant,owner,id,revision,record) VALUES(?1,?2,?3,0,?4)",
            params![
                scope.tenant,
                scope.owner,
                snapshot.record.workflow_id.0,
                encode(&snapshot.record)?
            ],
        )?;
        journal(&tx, scope, &snapshot.record, now)?;
        tx.commit()?;
        Ok(snapshot)
    }
    pub fn ready(
        &mut self,
        scope: &Scope,
        id: &str,
        expected: u64,
        now: DateTime<Utc>,
    ) -> Result<Snapshot> {
        self.change(scope, id, Some(expected), now, |tx, s| {
            ensure!(s.record.state == WorkflowState::Proposed, "not proposed");
            s.record.state = WorkflowState::Ready;
            clear(tx, scope, id)
        })
    }
    /// Expired running/claimed attempts can be reclaimed. Every claim creates a
    /// fresh attempt and generation. Ambiguous effects remain reconciliation-only.
    pub fn claim(
        &mut self,
        scope: &Scope,
        id: &str,
        expected: u64,
        now: DateTime<Utc>,
        seconds: i64,
    ) -> Result<(Snapshot, Claim)> {
        self.claim_as(scope, id, expected, now, seconds, None)
    }
    pub(super) fn claim_as(
        &mut self,
        scope: &Scope,
        id: &str,
        expected: u64,
        now: DateTime<Utc>,
        seconds: i64,
        worker: Option<&str>,
    ) -> Result<(Snapshot, Claim)> {
        let expires = lease_until(now, seconds)?;
        let token = Uuid::new_v4().to_string();
        let s = self.change(scope, id, Some(expected), now, |tx, s| {
            let old: Option<i64> = tx.query_row(
                "SELECT expires FROM workflows WHERE tenant=?1 AND owner=?2 AND id=?3",
                params![scope.tenant, scope.owner, id],
                |r| r.get(0),
            )?;
            ensure!(
                s.record.cancellation.is_none()
                    && (s.record.state == WorkflowState::Ready
                        || (matches!(
                            s.record.state,
                            WorkflowState::Claimed | WorkflowState::Running
                        ) && old.is_some_and(|v| v <= now.timestamp_millis()))),
                "not claimable"
            );
            s.record.generation = s
                .record
                .generation
                .checked_add(1)
                .context("generation overflow")?;
            s.record.attempt_id = AttemptId(Uuid::new_v4().to_string());
            s.record.state = WorkflowState::Claimed;
            tx.execute(
                "UPDATE workflows SET token=?4,expires=?5,worker=?6 WHERE tenant=?1 AND owner=?2 AND id=?3",
                params![scope.tenant, scope.owner, id, token, expires, worker],
            )?;
            Ok(())
        })?;
        let claim = Claim {
            workflow: id.into(),
            token,
            generation: s.record.generation,
        };
        Ok((s, claim))
    }
    pub fn start(
        &mut self,
        scope: &Scope,
        claim: &Claim,
        expected: u64,
        now: DateTime<Utc>,
    ) -> Result<Snapshot> {
        self.change(scope, &claim.workflow, Some(expected), now, |tx, s| {
            fence(tx, scope, claim, s, now)?;
            ensure!(s.record.state == WorkflowState::Claimed, "not claimed");
            s.record.state = WorkflowState::Running;
            Ok(())
        })
    }
    pub fn renew(
        &mut self,
        scope: &Scope,
        claim: &Claim,
        expected: u64,
        now: DateTime<Utc>,
        seconds: i64,
    ) -> Result<Snapshot> {
        let expires = lease_until(now, seconds)?;
        self.change(scope, &claim.workflow, Some(expected), now, |tx, s| {
            extend(tx, scope, claim, s, now, expires)
        })
    }
    pub fn complete(
        &mut self,
        scope: &Scope,
        claim: &Claim,
        expected: u64,
        completion: Completion,
        now: DateTime<Utc>,
    ) -> Result<Snapshot> {
        self.change(scope, &claim.workflow, Some(expected), now, |tx, s| {
            settle(tx, scope, claim, s, now, completion)
        })
    }
    /// Persist cancellation, which revokes dispatch fences before runtime teardown.
    /// The claim token is kept so its worker can durably observe the request.
    /// Completion that committed first is preserved.
    pub fn cancel(
        &mut self,
        scope: &Scope,
        id: &str,
        expected: u64,
        cancellation: Cancellation,
        now: DateTime<Utc>,
    ) -> Result<Snapshot> {
        self.change(scope, id, Some(expected), now, |_, s| {
            ensure!(
                s.record.request_cancellation(cancellation),
                "cancellation rejected"
            );
            Ok(())
        })
    }
    /// Caller confirms all owned execution has stopped. This is not a stop request.
    pub fn acknowledge_cancel(
        &mut self,
        scope: &Scope,
        id: &str,
        expected: u64,
        epoch: u64,
        now: DateTime<Utc>,
    ) -> Result<Snapshot> {
        self.change(scope, id, Some(expected), now, |tx, s| {
            ensure!(
                matches!(
                    s.record.state,
                    WorkflowState::CancelRequested | WorkflowState::Cancelling
                ) && s
                    .record
                    .cancellation
                    .as_ref()
                    .is_some_and(|c| c.epoch == epoch),
                "cancellation acknowledgement mismatch"
            );
            s.record.state = WorkflowState::Cancelled;
            clear(tx, scope, id)
        })
    }
    pub fn pending_events(&self, scope: &Scope, limit: usize) -> Result<Vec<WorkflowEvent>> {
        ensure!((1..=MAX_PAGE).contains(&limit), "invalid page limit");
        let mut stmt = self.conn.prepare(
            "SELECT event FROM events WHERE tenant=?1 AND owner=?2 AND ack=0 ORDER BY seq LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![scope.tenant, scope.owner, limit as i64], |r| {
            r.get::<_, String>(0)
        })?;
        rows.map(|r| decode(&r?)).collect()
    }
    /// Acknowledgement is durable and idempotent by scoped event identity.
    pub fn acknowledge(&mut self, scope: &Scope, id: &EventId) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE events SET ack=1 WHERE tenant=?1 AND owner=?2 AND id=?3",
            params![scope.tenant, scope.owner, id.0],
        )?;
        ensure!(changed == 1, "event not found");
        Ok(())
    }
    pub(super) fn change<F>(
        &mut self,
        scope: &Scope,
        id: &str,
        expected: Option<u64>,
        now: DateTime<Utc>,
        operation: F,
    ) -> Result<Snapshot>
    where
        F: FnOnce(&Transaction<'_>, &mut Snapshot) -> Result<()>,
    {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut s = load(&tx, scope, id)?;
        ensure!(
            expected.is_none_or(|e| e == s.revision),
            "revision conflict"
        );
        ensure!(!s.record.state.is_terminal(), "terminal workflow");
        operation(&tx, &mut s)?;
        s.revision = s.revision.checked_add(1).context("revision overflow")?;
        let revision = i64::try_from(s.revision)?;
        tx.execute(
            "UPDATE workflows SET revision=?4,record=?5 WHERE tenant=?1 AND owner=?2 AND id=?3",
            params![scope.tenant, scope.owner, id, revision, encode(&s.record)?],
        )?;
        journal(&tx, scope, &s.record, now)?;
        tx.commit()?;
        Ok(s)
    }
}
pub(super) fn load(conn: &Connection, scope: &Scope, id: &str) -> Result<Snapshot> {
    let row: Option<(i64, String)> = conn
        .query_row(
            "SELECT revision,record FROM workflows WHERE tenant=?1 AND owner=?2 AND id=?3",
            params![scope.tenant, scope.owner, id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((revision, json)) = row else {
        bail!("workflow not found")
    };
    let record: WorkflowRecord = decode(&json)?;
    validate(&record)?;
    ensure!(record.workflow_id.0 == id, "stored identity mismatch");
    Ok(Snapshot {
        record,
        revision: u64::try_from(revision)?,
    })
}
pub(super) fn fence(
    conn: &Connection,
    scope: &Scope,
    claim: &Claim,
    snapshot: &Snapshot,
    now: DateTime<Utc>,
) -> Result<()> {
    let (token, expires): (Option<String>, Option<i64>) = conn.query_row(
        "SELECT token,expires FROM workflows WHERE tenant=?1 AND owner=?2 AND id=?3",
        params![scope.tenant, scope.owner, claim.workflow],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    ensure!(
        snapshot.record.generation == claim.generation
            && token.as_deref() == Some(&claim.token)
            && expires.is_some_and(|v| v > now.timestamp_millis())
            && snapshot.record.cancellation.is_none()
            && matches!(
                snapshot.record.state,
                WorkflowState::Claimed | WorkflowState::Running | WorkflowState::Verifying
            ),
        "stale, cancelled or expired claim"
    );
    Ok(())
}
pub(super) fn extend(
    tx: &Transaction<'_>,
    scope: &Scope,
    claim: &Claim,
    s: &Snapshot,
    now: DateTime<Utc>,
    expires: i64,
) -> Result<()> {
    fence(tx, scope, claim, s, now)?;
    let old: i64 = tx.query_row(
        "SELECT expires FROM workflows WHERE tenant=?1 AND owner=?2 AND id=?3",
        params![scope.tenant, scope.owner, claim.workflow],
        |r| r.get(0),
    )?;
    ensure!(expires > old, "renewal must extend lease");
    tx.execute(
        "UPDATE workflows SET expires=?4 WHERE tenant=?1 AND owner=?2 AND id=?3",
        params![scope.tenant, scope.owner, claim.workflow, expires],
    )?;
    Ok(())
}
/// Fenced result transition shared by `complete` and the runtime's `finish`.
pub(super) fn settle(
    tx: &Transaction<'_>,
    scope: &Scope,
    claim: &Claim,
    s: &mut Snapshot,
    now: DateTime<Utc>,
    completion: Completion,
) -> Result<()> {
    fence(tx, scope, claim, s, now)?;
    ensure!(s.record.state.can_accept_result(), "result not accepted");
    s.record.state = match completion {
        Completion::Completed => WorkflowState::Completed,
        Completion::Failed => WorkflowState::Failed,
    };
    clear(tx, scope, &claim.workflow)
}
fn clear(tx: &Transaction<'_>, scope: &Scope, id: &str) -> Result<()> {
    tx.execute(
        "UPDATE workflows SET token=NULL,expires=NULL,worker=NULL WHERE tenant=?1 AND owner=?2 AND id=?3",
        params![scope.tenant, scope.owner, id],
    )?;
    Ok(())
}
fn journal(
    tx: &Transaction<'_>,
    scope: &Scope,
    record: &WorkflowRecord,
    now: DateTime<Utc>,
) -> Result<()> {
    let event = WorkflowEvent {
        event_id: EventId(Uuid::new_v4().to_string()),
        workflow_id: record.workflow_id.clone(),
        attempt_id: record.attempt_id.clone(),
        generation: record.generation,
        state: record.state,
        occurred_at: now,
    };
    tx.execute(
        "INSERT INTO events(tenant,owner,id,event) VALUES(?1,?2,?3,?4)",
        params![scope.tenant, scope.owner, event.event_id.0, encode(&event)?],
    )?;
    Ok(())
}
