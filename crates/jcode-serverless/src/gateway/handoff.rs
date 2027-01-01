//! Cooperative rolling upgrade. Never accept a continuation supplied by a client.
//! The client only carries a one-use receipt for state stored by the old executor.
use super::*;
use anyhow::ensure;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(test)]
#[path = "handoff_tests.rs"]
mod tests;

const RECEIPT_TTL_SECS: u64 = 120;

pub(super) fn enough_time(expires: u64) -> bool {
    expires >= now_unix_s().saturating_add(RECEIPT_TTL_SECS)
}

fn legacy_format() -> u16 {
    1
}

#[derive(Default)]
pub(super) struct Headers {
    pub protocol: Option<u16>,
    pub enabled: bool,
    pub resume: Option<String>,
    /// A scoped route must never be treated as an unrestricted submission.
    pub requires_tool_scope: bool,
    pub grant_expires: u64,
    /// Optional desktop continuity fence for a fresh turn, not a resume.
    pub expected_revision: Option<String>,
}

#[derive(Clone, Copy)]
pub(super) struct Resume<'a> {
    pub token: &'a str,
    pub body: &'a [u8],
    pub scope: Option<&'a ToolScope>,
    pub grant_provider: Option<&'a str>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Pending {
    #[serde(default = "legacy_format")]
    checkpoint: u16,
    tenant: String,
    session: String,
    turn: String,
    token: String,
    expires: u64,
    #[serde(default)]
    reserved_routes: bool,
    // A typed round trip drops fields unknown to the draining generation.
    // Bind the receipt to the original bytes, but execute only the saved policy.
    #[serde(default)]
    request_sha256: Option<[u8; 32]>,
    // Verified on the original submission, never inferred from request.provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_provider: Option<String>,
    pub request: TurnRequest,
    pub state: Value,
    pub usage: Option<TurnUsage>,
}

impl Pending {
    fn matches_request(&self, body: &[u8]) -> Result<bool> {
        if let Some(expected) = self.request_sha256 {
            return Ok(expected == <[u8; 32]>::from(Sha256::digest(body)));
        }
        // Pre-digest gateways could ignore these client opt-ins. Never enable
        // them retroactively, or relax route, worker, history or input checks.
        let mut submitted: TurnRequest = serde_json::from_slice(body)?;
        if let (Some(saved), Some(incoming)) = (&self.request.context, &mut submitted.context) {
            incoming.feedback_enabled &= saved.feedback_enabled;
            incoming.supports_inline_html &= saved.supports_inline_html;
            incoming.retry_recoverable_rate_limits &= saved.retry_recoverable_rate_limits;
        }
        Ok(self.request.provider == submitted.provider
            && self.request.prompt == submitted.prompt
            && self.request.context == submitted.context)
    }
}

/// Held until the agent, its registry and its room lease have been dropped.
/// Different generations share the tenant volume but not their cancellation maps.
pub(super) struct Lease {
    lock: std::fs::File,
    store: crate::TenantStore,
    routes: LiveVaultRoutes,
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
            routes: ctx.vault_routes().clone(),
            session: session.to_owned(),
            path: PathBuf::from(format!("handoffs/{session}.json")),
        }))
    }
    pub async fn admit(&self, turn: &str, resume: Option<Resume<'_>>) -> Result<Option<Pending>> {
        let Some(raw) = self.store.read_optional(&self.path)? else {
            ensure!(resume.is_none(), "no pending handoff");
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
        let receipt = resume.map(|r| ct_eq(pending.token.as_bytes(), r.token.as_bytes()));
        let matches = match resume {
            Some(r) if owned && !expired && receipt == Some(true) && pending.turn == turn => {
                // A byte digest alone doesn't prove the draining executor
                // understood and persisted the restriction in those bytes.
                pending.checkpoint == upgrade::CHECKPOINT
                    && (pending.grant_provider.is_none()
                        || pending.grant_provider.as_deref() == r.grant_provider)
                    && pending.request.tool_scope() == r.scope
                    && pending.matches_request(r.body)?
            }
            _ => false,
        };
        match crate::isolation::handoff(owned, expired, pending.turn == turn, receipt, matches) {
            crate::isolation::Handoff::Reject => anyhow::bail!("handoff mismatch"),
            crate::isolation::Handoff::DiscardExpired => {
                self.store.remove_scoped(&self.path)?;
                return Ok(None);
            }
            crate::isolation::Handoff::Resume => {}
        }
        // Consume under the exclusive lease before admitting any new side effects.
        let consume = || self.store.remove_scoped(&self.path);
        if pending.reserved_routes {
            self.routes
                .reclaim(&pending.token, pending.expires, consume)
                .await?;
        } else {
            consume()?;
        }
        Ok(Some(pending))
    }
    pub async fn publish(
        &self,
        turn: &str,
        request: &TurnRequest,
        body: &[u8],
        grant_provider: Option<&str>,
        state: Value,
        usage: Option<TurnUsage>,
    ) -> Result<String> {
        let token = uuid::Uuid::new_v4().to_string();
        let expires = now_unix_s() + RECEIPT_TTL_SECS;
        let pending = Pending {
            checkpoint: upgrade::CHECKPOINT,
            tenant: self.store.tenant_id().as_key().into(),
            session: self.session.clone(),
            turn: turn.into(),
            token: token.clone(),
            expires,
            reserved_routes: self.routes.bridge(&token, expires).await?,
            request_sha256: Some(Sha256::digest(body).into()),
            grant_provider: grant_provider.map(str::to_owned),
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
    pub progress: Arc<super::cancellation::LiveProgress>,
    pub grant_expires: Option<u64>,
    pub resumed: std::cell::RefCell<Option<Value>>,
    pub outgoing: Arc<StdMutex<Option<Value>>>,
}
impl Boundary {
    fn can_yield(&self) -> bool {
        // Both the worker and /resume must reconnect with the original client
        // grant. The gateway's longer-lived internal grant cannot do that.
        if !self.drain.load(Ordering::Acquire) {
            return false;
        }
        if !self.grant_expires.is_some_and(enough_time) {
            self.stage(upgrade::Stage::GrantExpiring);
            return false;
        }
        if self.progress.lost_receipt.get().is_some() {
            self.stage(upgrade::Stage::UnknownOutcome);
            return false;
        }
        let p = self.progress.snapshot();
        !p.delivery_lost
            && p.runtime
                .as_ref()
                .is_none_or(|notice| notice.stage.can_retry())
    }

    fn stage(&self, next: upgrade::Stage) {
        self.progress.update(|p| {
            if let Some(notice) = p.runtime.as_mut()
                && notice.stage.can_retry()
                && notice.stage != next
            {
                notice.stage = next;
                p.seq += 1;
            }
        });
    }

    pub async fn run<T>(self, task: impl Future<Output = T>) -> T {
        CURRENT.scope(self, task).await
    }
}
/// Sample the local route when installing a turn's workspace permit. Unlike
/// `requested`, this includes mobile and non-migrating turns. An already
/// draining fallback must not acquire new reasons to hold idle devices.
pub fn before_drain() -> bool {
    CURRENT
        .try_with(|boundary| !boundary.drain.load(Ordering::Acquire))
        .unwrap_or(false)
}

/// Local agents and old clients never yield execution.
pub fn requested() -> bool {
    CURRENT.try_with(Boundary::can_yield).unwrap_or(false)
}
/// A temporary blocker is checked again at each complete boundary. Do not
/// publish a receipt, release the worker, or interrupt the running model.
pub fn deferred(stage: upgrade::Stage) -> bool {
    let _ = CURRENT.try_with(|b| b.stage(stage));
    false
}

/// A lost receipt pins the rest of this turn, including later tool rounds.
pub fn uncertain() {
    let _ = CURRENT.try_with(|b| {
        b.progress.lost_receipt.get_or_init(|| ());
    });
}

pub fn take_resume() -> Option<Value> {
    // Ordinary turns run without a handoff task-local scope.
    CURRENT.try_with(|b| b.resumed.take()).unwrap_or(None)
}
pub fn yield_state(state: Value) -> bool {
    CURRENT
        .try_with(|b| {
            if !b.can_yield() {
                return false;
            }
            b.stage(upgrade::Stage::Moving);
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
