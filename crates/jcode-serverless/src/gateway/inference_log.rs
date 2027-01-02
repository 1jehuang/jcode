//! Durable evidence, never a queue. The session lease and the existing turn
//! checkpoint fence a repeat POST before any provider work. Keep a separate
//! small snapshot for negotiated inference so that recording a callback or
//! a disconnect doesn't rewrite the prompt and conversation. Only the live
//! reader owns a resume cursor. Boot cannot construct one from these files.
use super::{cancellation, continuity, valid_session_id};
use crate::{TenantContext, TenantStore};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

#[derive(Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InferenceStep {
    Dispatched,
    Prefix,
    Callback,
    Answer,
    Detached,
    Reattached,
    Finished,
    Interrupted,
}

#[derive(Serialize, Clone, Copy)]
struct Position {
    id: u64,
    through: u64,
    step: InferenceStep,
}

#[derive(Serialize, Default)]
struct Snapshot {
    tenant_id: String,
    session_id: String,
    turn_id: String,
    dispatched: u64,
    reattachments: u64,
    finished: u64,
    interrupted: u64,
    pending: BTreeMap<u64, Position>,
    last: Option<Position>,
    #[serde(skip)]
    closed: bool,
}

struct State {
    store: TenantStore,
    // This registration identity, like the grant, must never go to disk.
    link: Uuid,
    snapshot: Mutex<Snapshot>,
}

impl State {
    fn write(&self, s: &Snapshot) -> Result<()> {
        self.store
            .replace_scoped(
                format!("inference/{}.json", s.session_id),
                &serde_json::to_vec(s)?,
            )
            .context("persist inference non-replay record")
    }
}

/// Cloned by provider forks. Cloning cannot extend the session lease.
#[derive(Clone, Default)]
pub struct InferenceLog(Option<Arc<State>>);

pub(super) struct Scope(Arc<State>);

impl Drop for Scope {
    fn drop(&mut self) {
        // Serialize with any outstanding fork before releasing the turn
        // lease. An unfinished cursor already means unknown, never retry.
        self.0
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed = true;
    }
}

pub(super) fn attach(
    ctx: &TenantContext,
    session: &str,
    turn: &str,
    progress: &cancellation::LiveProgress,
) -> Option<Scope> {
    let link = progress.worker.get()?.offer.capabilities.inference_link?;
    if !valid_session_id(session) || !continuity::uuid(turn) {
        return None;
    }
    let state = Arc::new(State {
        store: ctx.store().clone(),
        link,
        snapshot: Mutex::new(Snapshot {
            tenant_id: ctx.tenant_id().as_key().into(),
            session_id: session.into(),
            turn_id: turn.into(),
            ..Default::default()
        }),
    });
    if progress
        .inference
        .set(InferenceLog(Some(state.clone())))
        .is_err()
    {
        super::oplog::log("gateway inference scope already registered");
        return None;
    }
    Some(Scope(state))
}

pub struct InferenceCursor {
    state: Option<Arc<State>>,
    id: u64,
    through: u64,
}

impl InferenceLog {
    pub fn capture() -> Self {
        cancellation::current_progress()
            .and_then(|p| p.inference.get().cloned())
            .unwrap_or(Self(None))
    }

    /// Persist before enqueue. A storage error is not permission to fall back
    /// to legacy dispatch. No session registry lock is held across disk I/O.
    pub fn start(&self, id: u64, link: Option<Uuid>) -> Result<InferenceCursor> {
        if let Some(state) = &self.0 {
            ensure!(link == Some(state.link), "inference registration changed");
            let mut s = state.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            ensure!(
                !s.closed && !s.pending.contains_key(&id) && s.pending.len() < 16,
                "inference unavailable"
            );
            let pos = Position {
                id,
                through: 0,
                step: InferenceStep::Dispatched,
            };
            s.pending.insert(id, pos);
            s.dispatched += 1;
            if let Err(error) = state.write(&s) {
                s.pending.remove(&id);
                s.dispatched -= 1;
                return Err(error);
            }
        }
        Ok(InferenceCursor {
            state: self.0.clone(),
            id,
            through: 0,
        })
    }
}

impl InferenceCursor {
    pub fn record(&mut self, through: u64, step: InferenceStep) -> Result<()> {
        let Some(state) = &self.state else {
            return Ok(());
        };
        let mut s = state.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        ensure!(
            !s.closed && through >= self.through && s.pending.contains_key(&self.id),
            "stale inference cursor"
        );
        let pos = Position {
            id: self.id,
            through,
            step,
        };
        let terminal = matches!(step, InferenceStep::Finished | InferenceStep::Interrupted);
        if terminal {
            s.pending.remove(&self.id);
            if step == InferenceStep::Finished {
                s.finished += 1;
            } else {
                s.interrupted += 1;
            }
        } else {
            s.pending.insert(self.id, pos);
            if step == InferenceStep::Reattached {
                s.reattachments += 1;
            }
        }
        s.last = Some(pos);
        self.through = through;
        let result = state.write(&s);
        drop(s);
        if terminal {
            self.state = None;
        }
        result.context("hosted turn outcome unknown: inference checkpoint unavailable")
    }
}

impl Drop for InferenceCursor {
    fn drop(&mut self) {
        // The prior durable pending record is itself a fence if storage fails.
        if self
            .record(self.through, InferenceStep::Interrupted)
            .is_err()
        {
            super::oplog::log("gateway retained a pending inference fence after interruption");
        }
    }
}

#[cfg(test)]
mod tests;
