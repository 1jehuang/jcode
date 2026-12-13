//! Cooperative rolling upgrade. Never accept a continuation supplied by a client.
//! The client only carries a one-use receipt for state stored by the old executor.
use super::*;
use anyhow::ensure;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
pub(super) struct Headers {
    pub enabled: bool,
    pub resume: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Pending {
    tenant: String,
    session: String,
    turn: String,
    token: String,
    expires: u64,
    request: TurnRequest,
    state: Value,
    usage: Option<TurnUsage>,
}

/// Held until the agent, its registry and its room lease have been dropped.
/// Different generations share the tenant volume but not their cancellation maps.
pub(super) struct Lease {
    lock: std::fs::File,
    store: crate::TenantStore,
    session: String,
    path: PathBuf,
}
impl Drop for Lease {
    fn drop(&mut self) {
        // A concurrent process launch can temporarily inherit the open file
        // description until exec. Release the advisory lock before close.
        if let Err(error) = self.lock.unlock() {
            super::oplog::log(format!("handoff lease unlock failed: {error}"));
        }
    }
}
impl Lease {
    /// None means a live owner. Never conflate a storage failure with contention.
    pub fn acquire(ctx: &TenantContext, session: &str) -> Result<Option<Self>> {
        ensure!(valid_session_id(session), "invalid turn scope");
        let lock = ctx
            .store()
            .scoped_lock_file(format!("handoffs/{session}.lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        Ok(Some(Self {
            lock,
            store: ctx.store().clone(),
            session: session.to_owned(),
            path: PathBuf::from(format!("handoffs/{session}.json")),
        }))
    }
    pub fn admit(
        &self,
        turn: &str,
        request: &TurnRequest,
        token: Option<&str>,
    ) -> Result<Option<(Value, Option<TurnUsage>)>> {
        let Some(raw) = self.store.read_optional(&self.path)? else {
            ensure!(token.is_none(), "no pending handoff");
            return Ok(None);
        };
        let pending: Pending = serde_json::from_slice(&raw)?;
        let owned = crate::isolation::owns_session(
            self.store.tenant_id().as_key(),
            &self.session,
            &pending.tenant,
            &pending.session,
        );
        let expired = pending.expires < now_unix_s();
        let receipt = token.map(|t| ct_eq(pending.token.as_bytes(), t.as_bytes()));
        let matches = owned
            && !expired
            && receipt == Some(true)
            && pending.request.provider == request.provider
            && pending.request.prompt == request.prompt
            && serde_json::to_value(&pending.request.context)?
                == serde_json::to_value(&request.context)?;
        match crate::isolation::handoff(owned, expired, pending.turn == turn, receipt, matches) {
            crate::isolation::Handoff::Reject => anyhow::bail!("handoff mismatch"),
            crate::isolation::Handoff::DiscardExpired => {
                self.store.remove_scoped(&self.path)?;
                return Ok(None);
            }
            crate::isolation::Handoff::Resume => {}
        }
        // Consume under the exclusive lease before admitting any new side effects.
        self.store.remove_scoped(&self.path)?;
        Ok(Some((pending.state, pending.usage)))
    }
    pub fn publish(
        &self,
        turn: &str,
        request: &TurnRequest,
        state: Value,
        usage: Option<TurnUsage>,
    ) -> Result<String> {
        let token = uuid::Uuid::new_v4().to_string();
        let pending = Pending {
            tenant: self.store.tenant_id().as_key().into(),
            session: self.session.clone(),
            turn: turn.into(),
            token: token.clone(),
            expires: now_unix_s() + 120,
            request: request.clone(),
            state,
            usage,
        };
        self.store
            .replace_scoped(&self.path, &serde_json::to_vec(&pending)?)?;
        Ok(token)
    }
}

tokio::task_local! {static CURRENT: Boundary;}
pub(super) struct Boundary {
    pub drain: Arc<AtomicBool>,
    pub enabled: bool,
    pub resumed: std::cell::RefCell<Option<Value>>,
    pub outgoing: Arc<StdMutex<Option<Value>>>,
}
impl Boundary {
    pub async fn run<T>(self, task: impl Future<Output = T>) -> T {
        CURRENT.scope(self, task).await
    }
}
/// Local agents and old clients never yield execution.
pub fn requested() -> bool {
    CURRENT
        .try_with(|b| b.enabled && b.drain.load(Ordering::Acquire))
        .unwrap_or(false)
}
pub fn take_resume() -> Option<Value> {
    // Ordinary turns run without a handoff task-local scope.
    CURRENT.try_with(|b| b.resumed.take()).unwrap_or(None)
}
pub fn yield_state(state: Value) -> bool {
    CURRENT
        .try_with(|b| {
            if !b.enabled || !b.drain.load(Ordering::Acquire) {
                return false;
            }
            *b.outgoing.lock().unwrap_or_else(|e| e.into_inner()) = Some(state);
            true
        })
        .unwrap_or(false)
}

/// Count provider work across all legs, preserving unknown measurements.
pub(super) fn merge_usage(previous: Option<TurnUsage>, result: &mut TurnResult) {
    if let (Some(a), Some(b)) = (previous, result.usage.as_mut()) {
        let sum = |x: Option<u64>, y: Option<u64>| x.zip(y).and_then(|(x, y)| x.checked_add(y));
        b.tokens = sum(a.tokens, b.tokens);
        b.input_tokens = sum(a.input_tokens, b.input_tokens);
        b.output_tokens = sum(a.output_tokens, b.output_tokens);
        b.api_cost_usd = a.api_cost_usd.zip(b.api_cost_usd).map(|(x, y)| x + y);
    }
}
