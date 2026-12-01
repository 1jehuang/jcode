//! Purpose: Persist immutable effect identity before single dispatch exposure, including result-committed outbox intents, and require reconciliation after uncertain outcomes.
//! Invariants: Exposing an intent commits uncertainty first and succeeds at most once per idempotency key; replacement attempts cannot directly settle prior effects and resolved receipts cannot be rebound.
//! Outbound module/file tree:
//! crates/jcode-workflow-store/src/effects.rs
//! ├── crates/jcode-workflow-store/src/lib.rs
//! ├── crates/jcode-workflow-store/src/repository.rs
//! ├── crates/jcode-workflow-types/src/lib.rs
//! ├── external: anyhow [runtime]
//! ├── external: chrono [runtime]
//! └── external: rusqlite [runtime]
//! Inbound consuming file tree:
//! crates/jcode-workflow-store/src/effects.rs
//! ├── crates/jcode-workflow-store/src/lib.rs
//! ├── crates/jcode-workflow-store/src/recovery_tests.rs
//! ├── crates/jcode-workflow-store/src/runtime.rs
//! ├── crates/jcode-workflow-store/src/runtime_tests.rs
//! └── crates/jcode-workflow-store/src/tests.rs
use super::repository::{fence, load};
use super::*;
use anyhow::bail;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use types::{EffectIntent, EffectOutcome};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectStatus {
    Prepared,
    NeedsReconciliation,
    Resolved,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectEntry {
    pub intent: EffectIntent,
    pub status: EffectStatus,
    pub outcome: Option<EffectOutcome>,
}
impl WorkflowStore {
    /// Returns an inspectable intent, not permission to dispatch. Identity and
    /// idempotency key cannot be rebound, even across workflow attempts.
    pub fn prepare_effect(
        &mut self,
        scope: &Scope,
        claim: &Claim,
        expected: u64,
        intent: EffectIntent,
        now: DateTime<Utc>,
    ) -> Result<EffectEntry> {
        identifier(&intent.effect_id)?;
        identifier(&intent.idempotency_key)?;
        identifier(&intent.operation)?;
        identifier(&intent.input_digest)?;
        let json = encode(&intent)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let snapshot = load(&tx, scope, &claim.workflow)?;
        ensure!(snapshot.revision == expected, "revision conflict");
        fence(&tx, scope, claim, &snapshot, now)?;
        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT id,workflow FROM effects WHERE tenant=?1 AND owner=?2 AND (id=?3 OR idem=?4)",
                params![
                    scope.tenant,
                    scope.owner,
                    intent.effect_id,
                    intent.idempotency_key
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((id, workflow)) = existing {
            ensure!(
                id == intent.effect_id && workflow == claim.workflow,
                "effect identity conflict"
            );
            let entry = read(&tx, scope, &id)?;
            ensure!(entry.intent == intent, "effect identity conflict");
            tx.commit()?;
            return Ok(entry);
        }
        tx.execute("INSERT INTO effects(tenant,owner,workflow,id,idem,intent,status,generation,attempt) VALUES(?1,?2,?3,?4,?5,?6,'prepared',?7,?8)",params![scope.tenant,scope.owner,claim.workflow,intent.effect_id,intent.idempotency_key,json,i64::try_from(snapshot.record.generation)?,snapshot.record.attempt_id.0])?;
        tx.commit()?;
        Ok(EffectEntry {
            intent,
            status: EffectStatus::Prepared,
            outcome: None,
        })
    }
    /// Commits ambiguity BEFORE returning the dispatch intent. This succeeds
    /// once only. A dropped response or restarted caller must reconcile, never
    /// repeat this method as an implicit external retry.
    pub fn expose_effect(
        &mut self,
        scope: &Scope,
        claim: &Claim,
        expected: u64,
        id: &str,
        now: DateTime<Utc>,
    ) -> Result<EffectIntent> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let snapshot = load(&tx, scope, &claim.workflow)?;
        ensure!(snapshot.revision == expected, "revision conflict");
        fence(&tx, scope, claim, &snapshot, now)?;
        effect_fence(&tx, scope, claim, &snapshot, id)?;
        let entry = read(&tx, scope, id)?;
        ensure!(
            entry.status == EffectStatus::Prepared,
            "effect requires reconciliation, not replay"
        );
        let changed = tx.execute("UPDATE effects SET status='uncertain' WHERE tenant=?1 AND owner=?2 AND id=?3 AND workflow=?4 AND status='prepared'",params![scope.tenant,scope.owner,id,claim.workflow])?;
        ensure!(changed == 1, "effect workflow mismatch");
        tx.commit()?;
        Ok(entry.intent)
    }
    pub fn effect(&self, scope: &Scope, id: &str) -> Result<EffectEntry> {
        read(&self.conn, scope, id)
    }
    /// Only a live current claim can record a direct result. Expired attempts
    /// cannot settle effects. An admitted reconciler uses reconcile_effect.
    pub fn settle_effect(
        &mut self,
        scope: &Scope,
        claim: &Claim,
        expected: u64,
        id: &str,
        outcome: EffectOutcome,
        now: DateTime<Utc>,
    ) -> Result<EffectEntry> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let snapshot = load(&tx, scope, &claim.workflow)?;
        ensure!(snapshot.revision == expected, "revision conflict");
        fence(&tx, scope, claim, &snapshot, now)?;
        effect_fence(&tx, scope, claim, &snapshot, id)?;
        resolve(&tx, scope, id, &outcome)?;
        let entry = read(&tx, scope, id)?;
        tx.commit()?;
        Ok(entry)
    }
    /// Storage-only reconciliation receipt. Caller must separately admit the
    /// reconciler and obtain external evidence. This never exposes an intent
    /// for dispatch, even if reconciliation concludes the effect was rejected.
    pub fn reconcile_effect(
        &mut self,
        scope: &Scope,
        id: &str,
        outcome: EffectOutcome,
    ) -> Result<EffectEntry> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        resolve(&tx, scope, id, &outcome)?;
        let entry = read(&tx, scope, id)?;
        tx.commit()?;
        Ok(entry)
    }
    /// Outbox intents committed with a result that no dispatcher has exposed yet.
    pub fn pending_outbox_effects(&self, scope: &Scope, limit: usize) -> Result<Vec<EffectIntent>> {
        ensure!((1..=MAX_PAGE).contains(&limit), "invalid page limit");
        let mut stmt = self.conn.prepare(
            "SELECT intent FROM effects WHERE tenant=?1 AND owner=?2 AND outbox=1 AND status='prepared' ORDER BY rowid LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![scope.tenant, scope.owner, limit as i64], |r| {
            r.get::<_, String>(0)
        })?;
        rows.map(|r| decode(&r?)).collect()
    }
    /// Exposes an outbox intent at most once per idempotency key, committing
    /// uncertainty first. `None` means it was already exposed or is not an
    /// outbox effect; its outcome is then recorded through `reconcile_effect`.
    pub fn dispatch_outbox_effect(
        &mut self,
        scope: &Scope,
        id: &str,
    ) -> Result<Option<EffectIntent>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let entry = read(&tx, scope, id)?;
        let changed = tx.execute("UPDATE effects SET status='uncertain' WHERE tenant=?1 AND owner=?2 AND id=?3 AND outbox=1 AND status='prepared'",params![scope.tenant,scope.owner,id])?;
        tx.commit()?;
        Ok((changed == 1).then_some(entry.intent))
    }
}
/// Inserts inside the caller's result transaction; unique id and idempotency
/// key constraints reject rebinding and roll the whole result back.
pub(super) fn record_outbox(
    conn: &rusqlite::Connection,
    scope: &Scope,
    snapshot: &Snapshot,
    intent: &EffectIntent,
) -> Result<()> {
    identifier(&intent.effect_id)?;
    identifier(&intent.idempotency_key)?;
    identifier(&intent.operation)?;
    identifier(&intent.input_digest)?;
    conn.execute("INSERT INTO effects(tenant,owner,workflow,id,idem,intent,status,generation,attempt,outbox) VALUES(?1,?2,?3,?4,?5,?6,'prepared',?7,?8,1)",params![scope.tenant,scope.owner,snapshot.record.workflow_id.0,intent.effect_id,intent.idempotency_key,encode(intent)?,i64::try_from(snapshot.record.generation)?,snapshot.record.attempt_id.0])?;
    Ok(())
}
fn effect_fence(
    conn: &rusqlite::Connection,
    scope: &Scope,
    claim: &Claim,
    snapshot: &Snapshot,
    id: &str,
) -> Result<()> {
    let (workflow, generation, attempt): (String, i64, String) = conn.query_row(
        "SELECT workflow,generation,attempt FROM effects WHERE tenant=?1 AND owner=?2 AND id=?3",
        params![scope.tenant, scope.owner, id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    ensure!(
        workflow == claim.workflow
            && u64::try_from(generation)? == claim.generation
            && attempt == snapshot.record.attempt_id.0,
        "effect belongs to another attempt, reconcile required"
    );
    Ok(())
}
fn resolve(
    conn: &rusqlite::Connection,
    scope: &Scope,
    id: &str,
    outcome: &EffectOutcome,
) -> Result<()> {
    let entry = read(conn, scope, id)?;
    ensure!(
        entry.status != EffectStatus::Prepared,
        "unexposed effect has no external outcome"
    );
    if entry.status == EffectStatus::Resolved {
        ensure!(
            entry.outcome.as_ref() == Some(outcome),
            "conflicting effect outcome"
        );
        return Ok(());
    }
    let (status, json) = if matches!(outcome, EffectOutcome::NeedsReconciliation) {
        ("uncertain", None)
    } else {
        ("resolved", Some(encode(outcome)?))
    };
    conn.execute(
        "UPDATE effects SET status=?4,outcome=?5 WHERE tenant=?1 AND owner=?2 AND id=?3",
        params![scope.tenant, scope.owner, id, status, json],
    )?;
    Ok(())
}
fn read(conn: &rusqlite::Connection, scope: &Scope, id: &str) -> Result<EffectEntry> {
    let row: Option<(String, String, Option<String>)> = conn
        .query_row(
            "SELECT intent,status,outcome FROM effects WHERE tenant=?1 AND owner=?2 AND id=?3",
            params![scope.tenant, scope.owner, id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((json, status, outcome)) = row else {
        bail!("effect not found")
    };
    let status = match status.as_str() {
        "prepared" => EffectStatus::Prepared,
        "uncertain" => EffectStatus::NeedsReconciliation,
        "resolved" => EffectStatus::Resolved,
        _ => bail!("corrupt effect status"),
    };
    let intent: EffectIntent = decode(&json)?;
    ensure!(intent.effect_id == id, "effect identity corruption");
    let outcome = outcome.map(|s| decode(&s)).transpose()?;
    ensure!(
        (status == EffectStatus::Resolved) == outcome.is_some(),
        "corrupt effect receipt"
    );
    Ok(EffectEntry {
        intent,
        status,
        outcome,
    })
}
