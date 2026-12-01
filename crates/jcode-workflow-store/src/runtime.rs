//! Purpose: Register workers, claim runnable work with fencing tokens, heartbeat leases, observe cooperative cancellation and commit results with outbox effect intents.
//! Invariants: Claims, heartbeats and results are fenced by claim token and generation, never by caller revision alone; takeover only follows lease expiry; cancelled work is never claimable; a result and its effect intents commit or roll back together.
//! Outbound module/file tree:
//! crates/jcode-workflow-store/src/runtime.rs
//! ├── crates/jcode-workflow-store/src/effects.rs
//! ├── crates/jcode-workflow-store/src/lib.rs
//! ├── crates/jcode-workflow-store/src/repository.rs
//! ├── crates/jcode-workflow-types/src/lib.rs
//! ├── external: anyhow [runtime]
//! ├── external: chrono [runtime]
//! └── external: rusqlite [runtime]
//! Inbound consuming file tree:
//! crates/jcode-workflow-store/src/runtime.rs
//! ├── crates/jcode-workflow-store/src/lib.rs
//! ├── crates/jcode-workflow-store/src/recovery_tests.rs
//! └── crates/jcode-workflow-store/src/runtime_tests.rs
use super::effects::record_outbox;
use super::repository::{extend, settle};
use super::*;
use rusqlite::params;
use types::{EffectIntent, WorkflowState};

/// Durable worker identity in one scope. Registration is idempotent across restarts.
#[derive(Debug, Clone)]
pub struct Worker {
    id: String,
}
impl Worker {
    pub fn id(&self) -> &str {
        &self.id
    }
}

impl WorkflowStore {
    pub fn register_worker(
        &mut self,
        scope: &Scope,
        id: &str,
        now: DateTime<Utc>,
    ) -> Result<Worker> {
        identifier(id)?;
        self.conn.execute(
            "INSERT INTO workers(tenant,owner,id,registered) VALUES(?1,?2,?3,?4) ON CONFLICT DO NOTHING",
            params![scope.tenant, scope.owner, id, now.timestamp_millis()],
        )?;
        Ok(Worker { id: id.into() })
    }
    /// Claims the oldest runnable workflow: Ready, or Claimed/Running with an
    /// expired lease, never one with pending cancellation. Takeover increments
    /// the generation and replaces the token, fencing the previous holder.
    pub fn claim_next(
        &mut self,
        scope: &Scope,
        worker: &Worker,
        now: DateTime<Utc>,
        seconds: i64,
    ) -> Result<Option<(Snapshot, Claim)>> {
        let registered: i64 = self.conn.query_row(
            "SELECT count(*) FROM workers WHERE tenant=?1 AND owner=?2 AND id=?3",
            params![scope.tenant, scope.owner, worker.id],
            |r| r.get(0),
        )?;
        ensure!(registered == 1, "unregistered worker");
        // shortcut: scans one page of candidates, add a state/expiry index when queues grow past MAX_PAGE.
        let candidates = {
            let mut stmt = self.conn.prepare(
                "SELECT id,revision FROM workflows WHERE tenant=?1 AND owner=?2
                 AND json_extract(record,'$.cancellation') IS NULL
                 AND (json_extract(record,'$.state')='ready'
                  OR (json_extract(record,'$.state') IN ('claimed','running') AND expires<=?3))
                 ORDER BY rowid LIMIT ?4",
            )?;
            let rows = stmt.query_map(
                params![
                    scope.tenant,
                    scope.owner,
                    now.timestamp_millis(),
                    MAX_PAGE as i64
                ],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (id, revision) in candidates {
            let revision = u64::try_from(revision)?;
            match self.claim_as(scope, &id, revision, now, seconds, Some(&worker.id)) {
                Ok(claimed) => return Ok(Some(claimed)),
                // A competing claimer or canceller committed first; try the next candidate.
                Err(_) if self.get(scope, &id)?.revision != revision => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }
    /// Extends a live lease, fenced by token rather than revision. After a
    /// cancellation request it durably records observation instead: a returned
    /// `Cancelling` state means stop owned work, then call `acknowledge_cancel`.
    pub fn heartbeat(
        &mut self,
        scope: &Scope,
        claim: &Claim,
        now: DateTime<Utc>,
        seconds: i64,
    ) -> Result<Snapshot> {
        let expires = lease_until(now, seconds)?;
        self.change(scope, &claim.workflow, None, now, |tx, s| {
            if !matches!(
                s.record.state,
                WorkflowState::CancelRequested | WorkflowState::Cancelling
            ) {
                return extend(tx, scope, claim, s, now, expires);
            }
            let token: Option<String> = tx.query_row(
                "SELECT token FROM workflows WHERE tenant=?1 AND owner=?2 AND id=?3",
                params![scope.tenant, scope.owner, claim.workflow],
                |r| r.get(0),
            )?;
            ensure!(
                s.record.generation == claim.generation && token.as_deref() == Some(&claim.token),
                "stale claim cannot observe cancellation"
            );
            s.record.state = WorkflowState::Cancelling;
            Ok(())
        })
    }
    /// Commits the result, its outbox effect intents and the state event in one
    /// transaction, fenced by token. A reused effect id or idempotency key
    /// rejects the whole result. Completed results are immutable afterwards.
    pub fn finish(
        &mut self,
        scope: &Scope,
        claim: &Claim,
        completion: Completion,
        effects: &[EffectIntent],
        now: DateTime<Utc>,
    ) -> Result<Snapshot> {
        self.change(scope, &claim.workflow, None, now, |tx, s| {
            settle(tx, scope, claim, s, now, completion)?;
            for intent in effects {
                record_outbox(tx, scope, s, intent)?;
            }
            Ok(())
        })
    }
}
