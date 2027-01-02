//! Read-only desktop reattachment. A matching name, prompt, timestamp, or the
//! last answer in an arbitrary session export is never an anchor.
use super::notice::pending;
use super::{
    Anchor, Cursor, Fence, UNVERIFIED, desktop_hosted, interleaves, scope, valid_turn, writable,
};
use crate::message::{ContentBlock, Role};
use crate::serverless_client::{
    SERVERLESS_GRANT_ENV, SERVERLESS_PROVIDER_ENV, SERVERLESS_TENANT_ENV, SERVERLESS_URL_ENV,
    credential_lifecycle::GrantLifecycle, handoff, in_flight, preflight,
};
use crate::session::Session;
use anyhow::{Context, Result, ensure};
use jcode_serverless::auth_proxy::GRANT_HEADER;
use reqwest::StatusCode;
use serde::Deserialize;
use std::time::Duration;

#[path = "merge.rs"]
mod merge;
#[path = "relay_reload.rs"]
mod relay_reload;

const MAX_BYTES: usize = 16 * 1024 * 1024;
const LEGACY_WINDOW: usize = 32;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Commit {
    turn_id: String,
    prompt: String,
    response: String,
    mobile: bool,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum State {
    Ready,
    Active,
    Blocked,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    tenant_id: String,
    session_id: String,
    state: State,
    active_turn_id: Option<String>,
    failed_turn_id: Option<String>,
    revision: Option<String>,
    provider: Option<String>,
    reason: Option<String>,
    committed: Vec<Commit>,
}

impl Snapshot {
    fn validate(&self, tenant: &str, session: &str, anchor: Option<&str>) -> Result<()> {
        ensure!(
            self.tenant_id == tenant && self.session_id == session,
            UNVERIFIED
        );
        ensure!(
            self.provider
                .as_deref()
                .is_none_or(|p| matches!(p, "openai" | "anthropic")),
            UNVERIFIED
        );
        // Only a requested, contiguous phone suffix can exceed the legacy
        // window. The existing body limit still applies to the whole read.
        if self.committed.len() > LEGACY_WINDOW {
            ensure!(
                Some(self.committed[0].turn_id.as_str()) == anchor
                    && self.committed[1..].iter().all(|c| c.mobile),
                UNVERIFIED
            );
        }
        let mut seen = std::collections::HashSet::new();
        ensure!(
            self.revision.as_ref() == self.committed.last().map(|c| &c.turn_id)
                && self
                    .committed
                    .iter()
                    .map(|c| &c.turn_id)
                    .chain(&self.active_turn_id)
                    .chain(&self.failed_turn_id)
                    .all(|id| valid_turn(id) && seen.insert(id)),
            UNVERIFIED
        );
        ensure!(
            (self.state == State::Active) == self.active_turn_id.is_some()
                && (self.state == State::Blocked) == self.reason.is_some()
                && (self.state == State::Blocked || self.failed_turn_id.is_none())
                && (self.state != State::Ready || self.revision.is_some()),
            UNVERIFIED
        );
        Ok(())
    }

    fn evidence(&self, cursor: &Cursor) -> Result<Evidence> {
        let evidence = match self.reason.as_deref() {
            Some("unknown_outcome") => {
                Evidence::Unknown(self.failed_turn_id.clone().context(UNVERIFIED)?)
            }
            Some("failed") => Evidence::Failed(self.failed_turn_id.clone().context(UNVERIFIED)?),
            Some("interrupted" | "handoff") => Evidence::Interrupted,
            Some("unsupported") | None
                if self.active_turn_id.is_none() && self.failed_turn_id.is_none() =>
            {
                Evidence::Finished
            }
            None if self.state == State::Active => Evidence::Active,
            _ => anyhow::bail!(UNVERIFIED),
        };
        if let Some(pending) = &cursor.pending
            && !self.committed.iter().any(|c| c.turn_id == pending.turn_id)
        {
            // A different active or failed attempt is not evidence about ours.
            match &evidence {
                Evidence::Active => ensure!(
                    self.active_turn_id.as_ref() == Some(&pending.turn_id),
                    UNVERIFIED
                ),
                Evidence::Failed(id) | Evidence::Unknown(id) => {
                    ensure!(
                        id == &pending.turn_id
                            && cursor
                                .head
                                .as_ref()
                                .is_none_or(|h| self.revision.as_ref() == Some(&h.turn_id)),
                        UNVERIFIED
                    );
                }
                Evidence::Interrupted => (),
                Evidence::Finished => anyhow::bail!(UNVERIFIED),
            }
        }
        Ok(evidence)
    }
}

enum Evidence {
    Finished,
    Active,
    Interrupted,
    Failed(String),
    Unknown(String),
}

// No executable capability. Apply only against the same local revision with
// the same session lock held, including after a slow GET or a reconnect.
pub(crate) struct Check {
    cursor: Cursor,
    committed: Vec<Commit>,
    evidence: Evidence,
    legacy: bool,
}

/// A hint owned by the connection that stopped the turn, not permission to
/// send. Never infer a terminal result from Escape or the cancel POST's ACK.
pub(crate) struct StoppedSubmission(Cursor);

impl StoppedSubmission {
    pub(crate) fn capture(session: &str) -> Option<Self> {
        if !desktop_hosted() {
            return None;
        }
        let cursor = super::local_cursor(session)?;
        (cursor.in_current_scope(session) && cursor.pending.is_some() && cursor.fence.is_none())
            .then_some(Self(cursor))
    }
}

impl Recovery {
    /// Only a new input naming this durable pending turn, or the connection
    /// that explicitly stopped it, can request an in-place terminal check.
    pub(crate) async fn confirm_pending(
        &self,
        requested: Option<&str>,
        stopped: Option<StoppedSubmission>,
    ) -> Result<Check, &'static str> {
        let pending = self.cursor.pending.as_ref().ok_or(UNVERIFIED)?;
        let stopping = stopped.is_some_and(|s| s.0 == self.cursor);
        if self.volatile_only
            || !matches!(self.cursor.fence, None | Some(Fence::Waiting))
            || !requested.map_or(stopping, |id| id == pending.turn_id)
        {
            return Err(UNVERIFIED);
        }
        // Do not restart a grant exchange, turn POST or tool on a read timeout.
        let grant = self.check_grant().await.map_err(|error| {
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotConnected)
            {
                pending::CONNECTION
            } else {
                pending::ACCESS
            }
        })?;
        // The cancel RPC is independent of the local stream. A fast next
        // message can beat it, or catch the gateway publishing its receipt.
        // A single stalled connection must not consume the entire 15s window.
        // Bound the first two reads. The last gets the remaining caller budget.
        let mut delays = [100, 300].into_iter();
        let check = loop {
            let delay = delays.next();
            let read = self.read_check(&grant);
            let result = if delay.is_some() {
                tokio::time::timeout(Duration::from_secs(4), read)
                    .await
                    .unwrap_or_else(|elapsed| Err(elapsed.into()))
            } else {
                read.await
            };
            let retry = match &result {
                Ok(check) => stopping && check.active_pending(pending),
                Err(error) => {
                    error.is::<tokio::time::error::Elapsed>()
                        || error.downcast_ref::<reqwest::Error>().is_some_and(|e| {
                            preflight::transient_http(e)
                                || (stopping && e.status() == Some(StatusCode::CONFLICT))
                        })
                }
            };
            if retry && let Some(delay) = delay {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                continue;
            }
            break result.map_err(|error| pending_read_error(&error))?;
        };
        // A matching live turn is a definite refusal of the new input, not
        // evidence that the new message itself might have run. Leave the
        // observer and the original receipt intact.
        if check.active_pending(pending) {
            return Err(pending::ACTIVE);
        }
        // A failed *later* turn can follow a committed answer to ours. That
        // answer must be shown on reopen, not silently merged under new input.
        if check.committed.iter().any(|c| c.turn_id == pending.turn_id) {
            return Err(pending::REPLY);
        }
        if matches!(check.evidence, Evidence::Interrupted) {
            return Err(pending::INTERRUPTED);
        }
        if !matches!(&check.evidence, Evidence::Failed(id) | Evidence::Unknown(id) if id == &pending.turn_id)
            || check.committed.last().map(|c| &c.turn_id)
                != self.cursor.head.as_ref().map(|h| &h.turn_id)
        {
            return Err(pending::MISMATCH);
        }
        Ok(check)
    }
}

impl Check {
    fn active_pending(&self, pending: &Anchor) -> bool {
        !self.legacy
            && matches!(self.evidence, Evidence::Active)
            && !self.committed.iter().any(|c| c.turn_id == pending.turn_id)
    }
}

fn pending_read_error(error: &anyhow::Error) -> &'static str {
    let Some(http) = error.downcast_ref::<reqwest::Error>() else {
        return pending::MISMATCH;
    };
    match http.status() {
        Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => pending::ACCESS,
        Some(_) => pending::UNAVAILABLE,
        None if http.is_timeout() => pending::TIMEOUT,
        None => pending::CONNECTION,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Warning {
    Interrupted,
    Failed,
    Unknown,
    Unverified,
}

#[derive(Default)]
pub(crate) struct Outcome {
    pub changed: bool,
    pub active: bool,
    /// Only the exact, durably witnessed pending turn failed, with no new
    /// commits. A failure after a recovered answer is not such a receipt.
    pub pending_failed: bool,
    pub warning: Option<Warning>,
}

pub(crate) struct Recovery {
    owner: in_flight::Guard,
    session: String,
    tenant: String,
    provider: String,
    reader: ReceiptReader,
    credentials: GrantLifecycle,
    cursor: Cursor,
    interleaves: Vec<[u8; 32]>,
    volatile_only: bool,
}

pub(super) fn native_session(sid: &str) -> bool {
    jcode_serverless::gateway::valid_session_id(sid)
        && sid
            .strip_prefix("session_")
            .is_some_and(|s| !s.is_empty() && !s.starts_with("exec-"))
}

impl Recovery {
    pub(crate) fn observes(&self, session: &str) -> bool {
        self.session == session && self.cursor.in_current_scope(session)
    }

    pub(crate) fn refresh_witness(&self) -> Option<&str> {
        self.cursor.refresh.as_deref()
    }

    pub(crate) fn open(session: &Session, provider: &str) -> Result<Option<Self>> {
        let sid = &session.id;
        if provider != "serverless" || !desktop_hosted() || !session.has_serverless_route() {
            return Ok(None);
        }
        ensure!(native_session(sid) && writable(session), UNVERIFIED);
        let url = jcode_env::var(SERVERLESS_URL_ENV)?;
        let tenant = jcode_env::var(SERVERLESS_TENANT_ENV)?;
        let provider = jcode_env::var(SERVERLESS_PROVIDER_ENV)?;
        let mut owner = in_flight::enter(&url, sid)?.context(UNVERIFIED)?;
        let mut cursor = Cursor::load(sid, scope(&url, &tenant, sid))?;
        let mut volatile_only = false;
        if let Some(turn) = owner.previous()? {
            let turn_id = turn.to_string();
            if let Some(anchor) = cursor.pending.as_ref().or(cursor.head.as_ref()) {
                ensure!(turn_id == anchor.turn_id, UNVERIFIED);
            } else {
                // An older daemon left a UUID in the session lock. Bind it only
                // to an interrupted input tail and only after authenticating.
                let last = session.messages.last().context(UNVERIFIED)?;
                ensure!(
                    last.role == Role::User
                        && !last.has_context_display_role()
                        && !last
                            .content
                            .iter()
                            .any(|b| matches!(b, ContentBlock::ToolResult { .. }))
                        && cursor.declined.is_none()
                        && cursor.fence.is_none(),
                    UNVERIFIED
                );
                cursor = cursor.submitting(&last.id, &turn_id)?;
                volatile_only = true;
            }
        }
        if cursor.pending.is_none() && cursor.head.is_none() {
            ensure!(cursor.declined.is_none(), UNVERIFIED);
            return Ok(None);
        }
        ensure!(!tenant.is_empty(), UNVERIFIED);
        let reader = ReceiptReader::new(&url, sid)?;
        let credentials = GrantLifecycle::new(
            url,
            jcode_env::var(SERVERLESS_GRANT_ENV)?,
            provider.clone(),
            tenant.clone(),
        );
        Ok(Some(Self {
            owner,
            session: sid.clone(),
            tenant,
            provider,
            reader,
            credentials,
            interleaves: if volatile_only {
                Vec::new()
            } else {
                interleaves::Receipts::load(sid, &cursor)?
            },
            cursor,
            volatile_only,
        }))
    }

    pub(crate) fn transient(error: &anyhow::Error) -> bool {
        error.downcast_ref::<reqwest::Error>().is_some_and(|e| {
            e.is_connect()
                || e.is_timeout()
                || e.is_body()
                || e.status()
                    .is_some_and(|s| s.is_server_error() || s == StatusCode::CONFLICT)
        })
    }
}

struct ReceiptReader {
    endpoint: String,
    client: reqwest::Client,
}

impl ReceiptReader {
    fn new(url: &str, sid: &str) -> Result<Self> {
        let base = reqwest::Url::parse(url)?;
        ensure!(
            base.username().is_empty()
                && base.password().is_none()
                && base.query().is_none()
                && base.fragment().is_none()
                && (base.scheme() == "https"
                    || (base.scheme() == "http"
                        && matches!(base.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")))),
            UNVERIFIED
        );
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(super::RECEIPT_BUDGET)
            .build()?;
        let endpoint = format!("{}/v1/sessions/{sid}", url.trim_end_matches('/'));
        Ok(Self { client, endpoint })
    }

    async fn get(
        &self,
        path: &str,
        grant: &str,
        anchor: Option<&str>,
    ) -> Result<(StatusCode, Vec<u8>)> {
        let mut request = self
            .client
            .get(format!("{}{path}", self.endpoint))
            .header(GRANT_HEADER, grant);
        if let Some(id) = anchor {
            // Older gateways ignore this header and return their usual tail.
            request = request.header("X-Jcode-Desktop-Anchor", id);
        }
        let mut response = request.send().await?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Ok((status, Vec::new()));
        }
        response.error_for_status_ref()?;
        ensure!(
            matches!(status, StatusCode::OK | StatusCode::ACCEPTED)
                && response
                    .content_length()
                    .is_none_or(|n| n <= MAX_BYTES as u64),
            UNVERIFIED
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(chunk.len() <= MAX_BYTES - bytes.len(), UNVERIFIED);
            bytes.extend_from_slice(&chunk);
        }
        ensure!(bytes.trim_ascii_start().starts_with(b"{"), UNVERIFIED);
        Ok((status, bytes))
    }

    async fn snapshot(
        &self,
        grant: &str,
        tenant: &str,
        session: &str,
        anchor: Option<&str>,
    ) -> Result<Option<Snapshot>> {
        let (status, bytes) = self.get("/continuity", grant, anchor).await?;
        if status == StatusCode::OK {
            let snapshot: Snapshot = serde_json::from_slice(&bytes)?;
            snapshot.validate(tenant, session, anchor)?;
            if snapshot.reason.as_deref() != Some("legacy") {
                return Ok(Some(snapshot));
            }
            ensure!(
                snapshot.failed_turn_id.is_none() && snapshot.committed.is_empty(),
                UNVERIFIED
            );
        } else {
            ensure!(status == StatusCode::NOT_FOUND, UNVERIFIED);
        }
        Ok(None)
    }
}

impl Fence {
    fn unknown(turn_id: String) -> Self {
        Self::Unknown {
            turn_id,
            code: uuid::Uuid::new_v4().simple().to_string()[..12].to_owned(),
        }
    }
}

impl super::LocalInput {
    // Both a terminal conflict and a lost stream followed by a /result 404
    // need the authenticated checkpoint. Ask for it while we still
    // own this exact submission. This can only *add* a review requirement,
    // never advance the transcript, acknowledge an effect or permit a retry.
    pub(in crate::serverless_client) async fn confirm_tool_loss(
        &self,
        url: &str,
        grant: &str,
        turn: &str,
        provider: &str,
    ) -> Result<()> {
        let (tenant, _) = grant.split_once(':').context(UNVERIFIED)?;
        ensure!(
            native_session(&self.session)
                && !tenant.is_empty()
                && self.before.scope == scope(url, tenant, &self.session)
                && self.pending(turn),
            UNVERIFIED
        );
        let snapshot = ReceiptReader::new(url, &self.session)?
            .snapshot(grant, tenant, &self.session, None)
            .await?
            .context(UNVERIFIED)?;
        let mut cursor = self.before.submitting(&self.message, turn)?;
        ensure!(
            snapshot.provider.as_deref() == Some(provider)
                && snapshot.revision.as_ref() == cursor.head.as_ref().map(|h| &h.turn_id)
                && matches!(snapshot.evidence(&cursor)?, Evidence::Unknown(id) if id == turn)
                && self.pending(turn),
            UNVERIFIED
        );
        cursor.fence = Some(Fence::unknown(turn.to_owned()));
        cursor.save(&self.session)
    }
}

impl Recovery {
    async fn check_grant(&self) -> Result<String> {
        ensure!(self.cursor.in_current_scope(&self.session), UNVERIFIED);
        self.credentials.grant(&self.provider).await
    }

    pub(crate) async fn check(&self) -> Result<Check> {
        let grant = self.check_grant().await?;
        self.read_check(&grant).await
    }

    async fn read_check(&self, grant: &str) -> Result<Check> {
        ensure!(self.cursor.in_current_scope(&self.session), UNVERIFIED);
        let anchor = self
            .cursor
            .pending
            .as_ref()
            .or(self.cursor.head.as_ref())
            .map(|a| a.turn_id.as_str());
        if let Some(snapshot) = self
            .reader
            .snapshot(grant, &self.tenant, &self.session, anchor)
            .await?
        {
            let evidence = snapshot.evidence(&self.cursor)?;
            return Ok(Check {
                cursor: self.cursor.clone(),
                committed: snapshot.committed,
                evidence,
                legacy: false,
            });
        }
        // Never downgrade a reconciled conversation, or fall back after an
        // access denial, malformed reply, or wrong tenant/session/turn.
        ensure!(
            self.cursor.head.is_none() && !matches!(self.cursor.fence, Some(Fence::Unknown { .. })),
            UNVERIFIED
        );
        let turn_id = &self.cursor.pending.as_ref().context(UNVERIFIED)?.turn_id;
        let (status, bytes) = self
            .reader
            .get(&format!("/turns/{turn_id}/result"), grant, None)
            .await?;
        let (committed, evidence) = match status {
            StatusCode::ACCEPTED => {
                serde_json::from_slice::<jcode_serverless::gateway::LiveTurnProgress>(&bytes)?;
                (vec![], Evidence::Active)
            }
            StatusCode::OK => (
                vec![Commit {
                    turn_id: turn_id.clone(),
                    prompt: String::new(),
                    mobile: false,
                    response: handoff::exact_reply(&bytes, &self.session, turn_id)?,
                }],
                Evidence::Finished,
            ),
            _ => anyhow::bail!(UNVERIFIED),
        };
        Ok(Check {
            cursor: self.cursor.clone(),
            committed,
            evidence,
            legacy: true,
        })
    }

    fn verify_owner(&self, session: &Session, check: &Check) -> Result<()> {
        let mut saved = self.cursor.clone();
        if self.volatile_only {
            saved.pending = None;
        }
        ensure!(
            session.id == self.session
                && self.cursor.in_current_scope(&self.session)
                && session.has_serverless_route()
                && writable(session)
                && self.cursor == check.cursor
                && Cursor::load(&self.session, self.cursor.scope)? == saved
                && interleaves::Receipts::load(&self.session, &saved)? == self.interleaves,
            UNVERIFIED
        );
        if let Some(Fence::Unknown { turn_id, .. }) = &self.cursor.fence {
            ensure!(
                matches!(&check.evidence, Evidence::Unknown(id) if id == turn_id),
                UNVERIFIED
            );
        }
        Ok(())
    }

    fn advance(&mut self, next: Cursor) -> Result<()> {
        // Transcript first. If the process dies between writes, stable imported
        // row IDs let the next open finish without a second copy.
        if next != self.cursor || self.volatile_only {
            next.save(&self.session)?;
            self.cursor = next;
            self.volatile_only = false;
        }
        if self.cursor.pending.is_none() {
            self.interleaves.clear();
            self.owner.clear()?;
        }
        Ok(())
    }

    pub(crate) fn apply(&mut self, session: &mut Session, check: Check) -> Result<Outcome> {
        self.verify_owner(session, &check)?;
        let mut outcome = Outcome {
            active: matches!(check.evidence, Evidence::Active),
            ..Default::default()
        };
        let mut next = self.cursor.clone();
        if let Some(input) = &next.pending
            && !check.committed.iter().any(|c| c.turn_id == input.turn_id)
        {
            if let Some(head) = &next.head {
                ensure!(
                    head.position(session)? < input.position(session)?,
                    UNVERIFIED
                );
            }
            ensure!(
                merge::after_receipts(session, input, self)?.is_empty(),
                UNVERIFIED
            );
            if matches!(&check.evidence, Evidence::Failed(id) if id == &input.turn_id) {
                // Reject a changed revision before clearing the durable fence.
                // Refusing just this send would otherwise unlock the next tap.
                ensure!(
                    check.committed.last().map(|c| &c.turn_id)
                        == next.head.as_ref().map(|h| &h.turn_id),
                    UNVERIFIED
                );
                outcome.pending_failed = !self.volatile_only;
                next.pending = None;
            }
        } else {
            let anchor = next
                .pending
                .as_ref()
                .or(next.head.as_ref())
                .context(UNVERIFIED)?;
            let (rows, head) = merge::plan(session, anchor, self, &check.committed)?;
            if !rows.is_empty() {
                let before = session.messages.len();
                for row in rows {
                    session.append_stored_message(row);
                }
                if let Err(error) = session.save() {
                    session.truncate_messages(before);
                    return Err(error);
                }
                ensure!(writable(session), UNVERIFIED);
                outcome.changed = true;
                next.refresh = Some(uuid::Uuid::new_v4().to_string());
            }
            if head != *anchor || !outcome.active {
                next.declined = None;
            }
            next.pending = None;
            next.head = (!check.legacy).then_some(head);
        }
        next.fence = match check.evidence {
            Evidence::Finished => None,
            Evidence::Active => Some(Fence::Waiting),
            Evidence::Interrupted => {
                outcome.warning = Some(Warning::Interrupted);
                Some(Fence::Waiting)
            }
            Evidence::Failed(_) => {
                outcome.warning = Some(Warning::Failed);
                None
            }
            Evidence::Unknown(turn_id) => match &self.cursor.fence {
                Some(Fence::Acknowledged { turn_id: seen }) if seen == &turn_id => {
                    self.cursor.fence.clone()
                }
                old => {
                    outcome.warning = Some(Warning::Unknown);
                    // The live stream can already have recorded the warning
                    // without a refresh witness. Keep its local code stable.
                    if next.refresh.is_none() || !matches!(old, Some(Fence::Unknown { .. })) {
                        next.refresh = Some(uuid::Uuid::new_v4().to_string());
                    }
                    match old {
                        Some(Fence::Unknown { .. }) => old.clone(),
                        _ => Some(Fence::unknown(turn_id)),
                    }
                }
            },
        };
        self.advance(next)?;
        Ok(outcome)
    }

    /// This is a local acknowledgement, not evidence that an effect happened.
    /// A new authenticated GET must still name that exact terminal failure.
    pub(crate) fn acknowledge(
        &mut self,
        session: &Session,
        check: Check,
        code: &str,
    ) -> Result<()> {
        self.verify_owner(session, &check)?;
        let Some(Fence::Unknown {
            turn_id,
            code: expected,
        }) = &self.cursor.fence
        else {
            anyhow::bail!(UNVERIFIED)
        };
        ensure!(
            code == expected && matches!(&check.evidence, Evidence::Unknown(id) if id == turn_id),
            UNVERIFIED
        );
        if let Some(pending) = &self.cursor.pending {
            ensure!(
                pending.turn_id == *turn_id
                    && merge::after_receipts(session, pending, self)?.is_empty(),
                UNVERIFIED
            );
        }
        if let Some(head) = &self.cursor.head {
            head.position(session)?;
            ensure!(
                check
                    .committed
                    .last()
                    .is_some_and(|c| c.turn_id == head.turn_id),
                UNVERIFIED
            );
        }
        self.advance(Cursor {
            pending: None,
            refresh: None,
            fence: Some(Fence::Acknowledged {
                turn_id: turn_id.clone(),
            }),
            ..self.cursor.clone()
        })
    }
}
