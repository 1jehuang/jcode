//! Purpose: Own the daemon's workflow store beside the scheduled queue and record each admitted scheduled delivery as a claimed, heartbeated workflow whose success commits a notification outbox intent.
//! Invariants: The ScheduledQueue stays authoritative for delivery; the store path is canonicalized before a NOFOLLOW open; every result is fenced by the workflow claim; outbox intents are exposed at most once per idempotency key and send failures become NeedsReconciliation, never a resend.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/ambient/workflow_mirror.rs
//! ├── crates/jcode-app-core/src/ambient/paths.rs
//! ├── crates/jcode-app-core/src/ambient/workflow_mirror_tests.rs
//! ├── crates/jcode-base/src/logging.rs
//! ├── crates/jcode-workflow-store/src/lib.rs
//! ├── crates/jcode-workflow-types/src/lib.rs
//! ├── external: anyhow [runtime]
//! └── external: chrono [runtime]
use super::paths::ambient_dir;
use crate::logging;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use jcode_workflow_store::types::{
    AttemptId, Cancellation, CancellationReason, EffectIntent, EffectOutcome, WorkflowId,
    WorkflowRecord, WorkflowState,
};
use jcode_workflow_store::{Claim, Completion, Scope, Worker, WorkflowStore};
use std::path::Path;

#[cfg(test)]
#[path = "workflow_mirror_tests.rs"]
mod tests;

pub(super) const LEASE_SECONDS: i64 = 60;
const NOTIFY_OPERATION: &str = "ambient.delivery_notification";

/// One admitted delivery attempt, fenced by its workflow claim.
pub struct MirrorClaim {
    claim: Claim,
    revision: u64,
    last_beat: DateTime<Utc>,
}

/// Durable workflow record kept alongside the ScheduledQueue. The queue stays
/// authoritative for delivery; this store records the attempt and its outbox.
pub struct WorkflowMirror {
    store: WorkflowStore,
    scope: Scope,
    worker: Worker,
}

pub(super) fn workflow_id(item_id: &str) -> String {
    format!("ambient:{item_id}")
}

impl WorkflowMirror {
    /// Opens the daemon's store beside queue.json, under JCODE_HOME.
    pub fn open_default() -> Result<Self> {
        Self::open_in(&ambient_dir()?)
    }

    /// The store opens with NOFOLLOW, so resolve symlinked parents (macOS /var) first.
    pub fn open_in(dir: &Path) -> Result<Self> {
        let dir = dir.canonicalize().context("canonicalize workflow dir")?;
        let mut store = WorkflowStore::open(&dir.join("workflows.sqlite"))?;
        let scope = Scope::new("local", "ambient")?;
        let worker = store.register_worker(&scope, "ambient-runner", Utc::now())?;
        Ok(Self {
            store,
            scope,
            worker,
        })
    }

    /// Creates the workflow for a queue-admitted delivery and claims it. Any
    /// abandoned attempt (expired lease) claimed on the way is closed as Failed:
    /// the queue marks those Uncertain and never redelivers them.
    pub fn begin(&mut self, item_id: &str, now: DateTime<Utc>) -> Result<MirrorClaim> {
        let id = workflow_id(item_id);
        let record = WorkflowRecord::new(
            WorkflowId(id.clone()),
            AttemptId("initial".into()),
            format!("scheduled:{item_id}"),
        );
        let created = self.store.create(&self.scope, record, now)?;
        self.store.ready(&self.scope, &id, created.revision, now)?;
        while let Some((snapshot, claim)) =
            self.store
                .claim_next(&self.scope, &self.worker, now, LEASE_SECONDS)?
        {
            let running = self
                .store
                .start(&self.scope, &claim, snapshot.revision, now)?;
            if snapshot.record.workflow_id.0 == id {
                return Ok(MirrorClaim {
                    claim,
                    revision: running.revision,
                    last_beat: now,
                });
            }
            logging::warn(&format!(
                "Ambient workflow: recovered abandoned {} as failed",
                snapshot.record.workflow_id.0
            ));
            self.store
                .finish(&self.scope, &claim, Completion::Failed, &[], now)?;
        }
        anyhow::bail!("workflow {id} was not claimable")
    }

    /// Extends the lease at most once per second. False means stop delivery:
    /// cancellation was requested (and is now acknowledged) or the fence is stale.
    pub fn heartbeat(&mut self, held: &mut MirrorClaim, now: DateTime<Utc>) -> Result<bool> {
        if now - held.last_beat < chrono::Duration::seconds(1) {
            return Ok(true);
        }
        let snapshot = self
            .store
            .heartbeat(&self.scope, &held.claim, now, LEASE_SECONDS)?;
        held.last_beat = now;
        held.revision = snapshot.revision;
        if snapshot.record.state == WorkflowState::Cancelling {
            self.acknowledge(&snapshot.record.workflow_id.0, now)?;
            return Ok(false);
        }
        Ok(true)
    }

    /// Settles the attempt. Success records the notification as an outbox
    /// intent in the same transaction, keyed by the scheduled item id.
    pub fn finish(
        &mut self,
        held: MirrorClaim,
        item_id: &str,
        delivered: bool,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let (completion, effects) = if delivered {
            let intent = EffectIntent {
                effect_id: format!("notify:{item_id}"),
                idempotency_key: item_id.to_string(),
                operation: NOTIFY_OPERATION.into(),
                input_digest: format!("scheduled:{item_id}"),
            };
            (Completion::Completed, vec![intent])
        } else {
            (Completion::Failed, vec![])
        };
        self.store
            .finish(&self.scope, &held.claim, completion, &effects, now)?;
        Ok(())
    }

    /// Requests cancellation and, since the caller has stopped delivery, confirms it.
    pub fn cancel(&mut self, item_id: &str, now: DateTime<Utc>) -> Result<()> {
        let id = workflow_id(item_id);
        let snapshot = self.store.get(&self.scope, &id)?;
        if snapshot.record.state.is_terminal() {
            return Ok(());
        }
        let epoch = snapshot.record.cancellation.as_ref().map_or(0, |c| c.epoch) + 1;
        let cancellation = Cancellation {
            epoch,
            reason: CancellationReason::UserRequested,
            requested_at: now,
        };
        self.store
            .cancel(&self.scope, &id, snapshot.revision, cancellation, now)?;
        self.acknowledge(&id, now)
    }

    fn acknowledge(&mut self, id: &str, now: DateTime<Utc>) -> Result<()> {
        let snapshot = self.store.get(&self.scope, id)?;
        let epoch = snapshot.record.cancellation.as_ref().map_or(0, |c| c.epoch);
        self.store
            .acknowledge_cancel(&self.scope, id, snapshot.revision, epoch, now)?;
        Ok(())
    }

    /// Sends each pending outbox intent at most once per idempotency key:
    /// uncertainty is committed before `send`, so a crash mid-send leaves the
    /// effect NeedsReconciliation, never re-sent. Returns the number exposed.
    pub fn dispatch_outbox(
        &mut self,
        mut send: impl FnMut(&EffectIntent) -> Result<String>,
    ) -> Result<usize> {
        let mut sent = 0;
        for pending in self.store.pending_outbox_effects(&self.scope, 64)? {
            let Some(intent) = self
                .store
                .dispatch_outbox_effect(&self.scope, &pending.effect_id)?
            else {
                continue;
            };
            sent += 1;
            let outcome = match send(&intent) {
                Ok(receipt_digest) => EffectOutcome::Applied { receipt_digest },
                Err(_) => EffectOutcome::NeedsReconciliation,
            };
            self.store
                .reconcile_effect(&self.scope, &intent.effect_id, outcome)?;
        }
        Ok(sent)
    }

    #[cfg(test)]
    pub(super) fn store(&self) -> (&WorkflowStore, &Scope) {
        (&self.store, &self.scope)
    }
}
