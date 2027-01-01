//! Cooperative rolling upgrade. Never accept a continuation supplied by a client.
//! The client only carries a one-use receipt for state stored by the old executor.
use super::*;
use anyhow::{Context, ensure};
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
    /// Fresh account verification on a dedicated resume route. Never a bearer.
    pub workspace: bool,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mobile: Option<Mobile>,
    #[serde(default = "legacy_format")]
    checkpoint: u16,
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    pub claimed: HashSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_until: Option<u64>,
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

/// Direct phone messages are not native TurnRequest bytes. Their first
/// preparation stamps the user message and resolves mutable session settings.
/// Neither step may be repeated on the successor. No HTTP authority is saved.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Mobile {
    pub digest: [u8; 32],
    pub directory: Option<String>,
}

impl Mobile {
    pub fn digest(body: &[u8], inline: bool) -> [u8; 32] {
        // A native receiver that predates this marker cannot interpret the
        // digest as that of a valid JSON TurnRequest, even on rollback.
        Sha256::new()
            .chain_update(b"jcode.mobile.v1\0")
            .chain_update([u8::from(inline)])
            .chain_update(body)
            .finalize()
            .into()
    }

    /// Authenticated read only. This does not claim a turn. Lease::admit
    /// reloads and checks the record under lock, then executes only that copy.
    pub fn prepare(
        ctx: &TenantContext,
        session: &str,
        turn: &str,
        receipt: &str,
        expires: u64,
        digest: [u8; 32],
    ) -> Result<(TurnRequest, Option<String>)> {
        ensure!(valid_mobile_id(session), "not a mobile session");
        let raw = ctx
            .store()
            .read_scoped(format!("handoffs/{session}.json"))?;
        let saved: Pending = serde_json::from_slice(&raw)?;
        let mobile = saved.mobile.context("not a mobile checkpoint")?;
        ensure!(
            saved.tenant == ctx.tenant_id().as_key()
                && saved.session == session
                && saved.turn == turn
                && saved.expires >= now_unix_s()
                && saved.checkpoint == upgrade::CHECKPOINT
                && mobile.digest == digest
                && saved.workspace_until == Some(expires)
                && saved.grant_provider.as_deref() == Some(saved.request.provider.as_str())
                && saved.grant_provider == ctx.grant_provider
                && ct_eq(saved.token.as_bytes(), receipt.as_bytes()),
            "invalid mobile checkpoint"
        );
        Ok((saved.request, mobile.directory))
    }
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
    mobile: Option<Mobile>,
    verified_until: Option<u64>,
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
            mobile: ctx
                .mobile_workspace(session)
                .and_then(MobileWorkspace::handoff),
            verified_until: ctx
                .sandbox_workspace(session)
                .map(|w| w.git_authority().expires),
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
                    && pending.mobile == self.mobile
                    && pending.workspace_until == self.verified_until
                    && (pending.grant_provider.is_none()
                        || pending.grant_provider.as_deref() == r.grant_provider)
                    && pending.request.tool_scope() == r.scope
                    && match &self.mobile {
                        Some(m) => {
                            pending.request_sha256 == Some(m.digest)
                                && pending.grant_provider.is_some()
                                && self.verified_until.is_some()
                        }
                        None => pending.matches_request(r.body)?,
                    }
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
        output: impl Into<Output>,
        usage: Option<TurnUsage>,
    ) -> Result<String> {
        let token = uuid::Uuid::new_v4().to_string();
        let expires = now_unix_s() + RECEIPT_TTL_SECS;
        let Output {
            state,
            claimed,
            workspace_until,
        } = output.into();
        let pending = Pending {
            mobile: self.mobile.clone(),
            claimed,
            workspace_until,
            checkpoint: upgrade::CHECKPOINT,
            tenant: self.store.tenant_id().as_key().into(),
            session: self.session.clone(),
            turn: turn.into(),
            token: token.clone(),
            expires,
            reserved_routes: self.routes.bridge(&token, expires).await?,
            request_sha256: Some(
                self.mobile
                    .as_ref()
                    .map_or_else(|| Sha256::digest(body).into(), |m| m.digest),
            ),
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

pub(super) struct Output {
    state: Value,
    claimed: HashSet<String>,
    pub workspace_until: Option<u64>,
}

#[cfg(test)]
impl From<Value> for Output {
    fn from(state: Value) -> Self {
        Self {
            state,
            claimed: HashSet::new(),
            workspace_until: None,
        }
    }
}

tokio::task_local! {static CURRENT: Boundary;}
pub(super) struct Boundary {
    pub mobile: bool,
    pub drain: Arc<AtomicBool>,
    pub progress: Arc<super::cancellation::LiveProgress>,
    pub grant_expires: Option<u64>,
    pub resumed: std::cell::RefCell<Option<Value>>,
    pub claimed: std::cell::RefCell<HashSet<String>>,
    pub workspace: bool,
    pub outgoing: Arc<StdMutex<Option<Output>>>,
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
            && (!(self.mobile || self.workspace)
                || p.runtime
                    .as_ref()
                    .and_then(|n| n.target.as_ref())
                    .is_some_and(|t| t.can_resume(self.mobile)))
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
    CURRENT
        .try_with(|b| {
            b.stage(stage);
            false
        })
        .unwrap_or(false)
}

/// A lost receipt pins the rest of this turn, including later tool rounds.
pub fn uncertain() {
    // Outside a hosted turn there is no handoff to fence.
    CURRENT
        .try_with(|b| {
            b.progress.lost_receipt.get_or_init(|| ());
        })
        .unwrap_or(())
}

pub fn take_resume() -> Option<Value> {
    // Ordinary turns run without a handoff task-local scope.
    CURRENT.try_with(|b| b.resumed.take()).unwrap_or(None)
}

/// Set only by the verified direct mobile route, never by a missing native worker.
pub fn direct_mobile() -> bool {
    CURRENT.try_with(|b| b.mobile).unwrap_or(false)
}
/// Only a fresh, explicit account recheck on a compatible successor can
/// restore the option to choose an owner device. Never move its selection.
pub fn can_reverify_workspace() -> bool {
    CURRENT
        .try_with(|b| {
            b.workspace
                && b.progress
                    .snapshot()
                    .runtime
                    .as_ref()
                    .and_then(|n| n.target.as_ref())
                    .is_some_and(|next| next.can_resume(b.mobile))
        })
        .unwrap_or(false)
}

/// Includes tool callbacks that need not appear in the transcript and IDs
/// that compaction already removed. Consumed only by this turn's coordinator.
pub fn take_claims() -> HashSet<String> {
    // A local turn has no receipt to inherit. `unwrap_or_else` rather than
    // `unwrap_or_default`: the swallowed-error ratchet counts that form.
    CURRENT
        .try_with(|b| b.claimed.take())
        .unwrap_or_else(|_| HashSet::new())
}

#[cfg(test)]
pub fn yield_state(state: Value) -> bool {
    yield_with_claims(state, &HashSet::new())
}

pub fn yield_with_claims(state: Value, claimed: &HashSet<String>) -> bool {
    CURRENT
        .try_with(|b| {
            if !b.can_yield() {
                return false;
            }
            let workspace_until = if can_reverify_workspace() {
                b.grant_expires
            } else {
                None
            };
            // Serialize the final check and the transition with route changes.
            let accepted = b.progress.update(|p| {
                if !b.drain.load(Ordering::Acquire)
                    || p.delivery_lost
                    || !p.inbox.is_empty()
                    || b.progress.forwarding.load(Ordering::Acquire)
                    || b.progress.lost_receipt.get().is_some()
                {
                    return false;
                }
                if (b.mobile || b.workspace)
                    && (workspace_until.is_none()
                        || !p
                            .runtime
                            .as_ref()
                            .and_then(|n| n.target.as_ref())
                            .is_some_and(|t| t.can_resume(b.mobile)))
                {
                    return false;
                }
                if let Some(n) = p.runtime.as_mut() {
                    if !n.stage.can_retry() {
                        return false;
                    }
                    n.stage = upgrade::Stage::Moving;
                    p.seq += 1;
                }
                b.progress.leaving.set(()).is_ok()
            });
            if !accepted {
                return false;
            }
            *b.outgoing.lock().unwrap_or_else(|e| e.into_inner()) = Some(Output {
                state,
                claimed: claimed.clone(),
                workspace_until,
            });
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
