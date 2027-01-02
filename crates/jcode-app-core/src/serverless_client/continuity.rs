//! A desktop turn can outlive the client, its daemon, and even the runtime
//! directory. Keep a durable local witness, separate from the volatile process
//! lock. Never put a prompt, a response, an endpoint, or a grant in this file.
use super::{
    SERVERLESS_PROVIDER_ENV, SERVERLESS_TENANT_ENV, SERVERLESS_URL_ENV, in_flight, mobile_relay,
    optional_serverless_env,
};
use crate::session::Session;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

mod interleaves;
pub(crate) mod notice;
mod reopen;
#[cfg(test)]
pub(crate) mod tests;
pub(crate) use reopen::{Check, Outcome, Recovery, StoppedSubmission, Warning};

/// Sharing the *reader*, not a second file descriptor, serializes the
/// periodic observer with a fresh witnessed check. Empty once settled.
pub(crate) type RecoverySlot = tokio::sync::Mutex<Option<Recovery>>;

// Grant renewal and an authenticated checkpoint may outlast the short idle
// lock / bootstrap window. Never hold the agent across this network budget.
pub(crate) const RECEIPT_BUDGET: std::time::Duration = std::time::Duration::from_secs(15);

pub const UNVERIFIED: &str = "hosted turn outcome unknown: Could not verify this session's last serverless turn. Reopen the original chat before sending another message. Nothing was resent.";
pub const UNKNOWN_TOOL_OUTCOME: &str = "hosted turn outcome unknown: tool outcome unknown: The hosted turn stopped without a tool result. Check its effects in the original workspace before continuing.";
const REVISION: &str = "X-Jcode-Continuity-Revision";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Anchor {
    turn_id: String,
    message_id: String,
}

impl Anchor {
    fn position(&self, session: &Session) -> Result<usize> {
        let mut rows = session
            .messages
            .iter()
            .enumerate()
            .filter(|(_, row)| row.id == self.message_id);
        let (index, _) = rows.next().context(UNVERIFIED)?;
        ensure!(rows.next().is_none(), UNVERIFIED);
        Ok(index)
    }
}

fn reply_id(turn: &str) -> String {
    format!("message_hosted_{turn}_reply")
}

fn writable(session: &Session) -> bool {
    session.migration_lease_block().is_none()
        && !session.relay_storage_changed()
        && !crate::server::another_daemon_owns_session(&session.id)
}

fn valid_turn(id: &str) -> bool {
    uuid::Uuid::try_parse(id).is_ok_and(|uuid| !uuid.is_nil() && uuid.to_string() == id)
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Fence {
    Waiting,
    Unknown { turn_id: String, code: String },
    Acknowledged { turn_id: String },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    // One file per session, NOT per account. An account or endpoint change must
    // not make an outstanding submission look like a brand new conversation.
    scope: [u8; 32],
    // The local row at the last durably mirrored gateway revision.
    head: Option<Anchor>,
    // The precise input row, written before the first POST, until its answer
    // is saved. A stream failure or dropped future must not clear this.
    pending: Option<Anchor>,
    // A conflicting request was explicitly refused *before* admission. Its
    // prompt stays local, and is never a substitute for a remote commit.
    #[serde(default)]
    declined: Option<String>,
    #[serde(default)]
    fence: Option<Fence>,
    // A daemon notification is only a refresh hint. The TUI checks this
    // local, single-revision witness before asking for its current history.
    #[serde(default)]
    refresh: Option<String>,
}

fn scope(url: &str, tenant: &str, session: &str) -> [u8; 32] {
    Sha256::digest(format!(
        "{}\0{tenant}\0{session}",
        url.trim_end_matches('/')
    ))
    .into()
}

fn path(session: &str) -> Result<std::path::PathBuf> {
    let key = Sha256::digest(session.as_bytes());
    Ok(crate::storage::jcode_dir()?
        .join("cloud/native-turns")
        .join(format!("{key:x}.json")))
}

impl Cursor {
    fn valid(&self) -> bool {
        let fence_ok = match &self.fence {
            Some(Fence::Unknown { turn_id, code }) => {
                valid_turn(turn_id)
                    && code.len() == 12
                    && code.bytes().all(|c| c.is_ascii_hexdigit())
                    && self
                        .pending
                        .as_ref()
                        .map_or(self.head.is_some(), |p| p.turn_id == *turn_id)
            }
            Some(Fence::Acknowledged { turn_id }) => valid_turn(turn_id) && self.pending.is_none(),
            Some(Fence::Waiting) => self.pending.is_some() || self.head.is_some(),
            None => true,
        };
        fence_ok
            && self
                .head
                .iter()
                .chain(&self.pending)
                .all(|a| valid_turn(&a.turn_id) && !a.message_id.is_empty())
            && self
                .declined
                .as_ref()
                .is_none_or(|id| !id.is_empty() && self.pending.is_none())
            && self.refresh.as_deref().is_none_or(valid_turn)
    }

    fn in_current_scope(&self, session: &str) -> bool {
        desktop_hosted()
            && optional_serverless_env(SERVERLESS_URL_ENV)
                .zip(optional_serverless_env(SERVERLESS_TENANT_ENV))
                .is_some_and(|(url, tenant)| self.scope == scope(&url, &tenant, session))
    }

    fn load(session: &str, expected: [u8; 32]) -> Result<Self> {
        let path = path(session)?;
        let contents = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && !path.with_extension("bak").try_exists()? =>
            {
                return Ok(Self {
                    scope: expected,
                    head: None,
                    pending: None,
                    declined: None,
                    fence: None,
                    refresh: None,
                });
            }
            Err(_) => anyhow::bail!(UNVERIFIED),
        };
        // Do not automatically restore a backup: its pending turn or revision
        // can predate a newer accepted turn.
        let cursor: Self = serde_json::from_slice(&contents)?;
        ensure!(cursor.scope == expected && cursor.valid(), UNVERIFIED);
        Ok(cursor)
    }

    fn save(&self, session: &str) -> Result<()> {
        ensure!(self.valid() && self.in_current_scope(session), UNVERIFIED);
        crate::storage::write_json_secret(&path(session)?, self)
    }

    fn submitting(&self, message_id: &str, turn_id: &str) -> Result<Self> {
        ensure!(
            valid_turn(turn_id) && !message_id.is_empty() && self.pending.is_none(),
            UNVERIFIED
        );
        Ok(Self {
            refresh: None,
            fence: None,
            pending: Some(Anchor {
                turn_id: turn_id.to_owned(),
                message_id: message_id.to_owned(),
            }),
            ..self.clone()
        })
    }

    fn for_send(session: &Session, provider: &str) -> Result<Option<Self>> {
        if provider != "serverless" || !desktop_hosted() {
            return Ok(None);
        }
        let url = optional_serverless_env(SERVERLESS_URL_ENV).context(UNVERIFIED)?;
        let tenant = optional_serverless_env(SERVERLESS_TENANT_ENV).context(UNVERIFIED)?;
        let cursor = Self::load(&session.id, scope(&url, &tenant, &session.id))?;
        ensure!(
            cursor.pending.is_none()
                && cursor.declined.is_none()
                && matches!(cursor.fence, None | Some(Fence::Acknowledged { .. }))
                && writable(session),
            UNVERIFIED
        );
        if let Some(head) = &cursor.head {
            head.position(session)?;
        }
        Ok(Some(cursor))
    }
}

#[cfg(test)]
pub(crate) fn seed_pending_for_test(session: &Session, turn_id: &str) -> Result<()> {
    let row = session.messages.last().context(UNVERIFIED)?;
    ensure!(row.role == crate::message::Role::User, UNVERIFIED);
    Cursor::for_send(session, "serverless")?
        .context(UNVERIFIED)?
        .submitting(&row.id, turn_id)?
        .save(&session.id)
}

fn desktop_hosted() -> bool {
    !mobile_relay::read_only()
        && !mobile_relay::execution()
        && matches!(
            optional_serverless_env(SERVERLESS_PROVIDER_ENV).as_deref(),
            Some("openai" | "anthropic")
        )
}

// Claim before the daemon accepts or persists new input, not just at POST.
pub(crate) struct Permit {
    scope: [u8; 32],
    owner: in_flight::Guard,
}

pub(crate) fn admit(session: &Session, provider: &str) -> Result<Option<Permit>> {
    if provider != "serverless" || !desktop_hosted() {
        return Ok(None);
    }
    let url = optional_serverless_env(SERVERLESS_URL_ENV).context(UNVERIFIED)?;
    let mut owner = in_flight::enter(&url, &session.id)?.context(UNVERIFIED)?;
    ensure!(matches!(owner.previous(), Ok(None)), UNVERIFIED);
    let cursor = Cursor::for_send(session, provider)
        .map_err(|_| anyhow::anyhow!(UNVERIFIED))?
        .context(UNVERIFIED)?;
    Ok(Some(Permit {
        scope: cursor.scope,
        owner,
    }))
}

fn local_cursor(session: &str) -> Option<Cursor> {
    if !jcode_serverless::gateway::valid_session_id(session) {
        return None;
    }
    // A desktop hint requires a readable, valid primary witness. Never
    // substitute a backup or an empty cursor for a missing or damaged one.
    let Ok(path) = path(session) else {
        return None;
    };
    let Ok(bytes) = std::fs::read(path) else {
        return None;
    };
    let Ok(cursor) = serde_json::from_slice::<Cursor>(&bytes) else {
        return None;
    };
    cursor.valid().then_some(cursor)
}

/// Never accept a notification as transcript data or as a session selector.
pub fn verified_history_refresh(session: &str, witness: &str) -> bool {
    valid_turn(witness)
        && local_cursor(session).is_some_and(|cursor| {
            cursor.refresh.as_deref() == Some(witness)
                && (cursor.pending.is_none() || matches!(cursor.fence, Some(Fence::Unknown { .. })))
        })
}

/// The desktop has no grant. It can name the pending turn it saw when the
/// user pressed Enter, but only the owning daemon can verify the outcome.
pub fn pending_turn_id(session: &str) -> Option<String> {
    let cursor = local_cursor(session)?;
    match cursor.fence {
        None | Some(Fence::Waiting) => Some(cursor.pending?.turn_id),
        _ => None,
    }
}

pub fn unknown_turn_code(session: &str) -> Option<String> {
    let Fence::Unknown { code, .. } = local_cursor(session)?.fence? else {
        return None;
    };
    Some(code)
}

pub fn unknown_turn_warning(session: &str) -> Option<String> {
    let code = unknown_turn_code(session)?;
    Some(format!(
        "A tool may have run, but its outcome is unknown. Check the original workspace before continuing. After checking, type /acknowledge-turn {code} to allow new messages. This does not verify, undo or replay the tool."
    ))
}

// Provider messages deliberately omit local row IDs. Pass the ID to this
// request only, never through the provider wire, a shared map or a provider
// resume token. A fork, helper or unrelated task cannot inherit the binding.
tokio::task_local! { static INPUT: Tracking; }

// This belongs to the initiating peer input, never the agent, provider or
// durable cursor. Take it once when binding that row, before complete() spawns
// the HTTP driver. A later input in the same task cannot inherit it.
tokio::task_local! {
    static MOBILE_COMMAND: (String, std::cell::Cell<Option<uuid::Uuid>>);
}

pub(crate) fn with_mobile_command<F: Future>(
    session: &str,
    command: Option<uuid::Uuid>,
    turn: F,
) -> impl Future<Output = F::Output> + use<F> {
    MOBILE_COMMAND.scope((session.to_owned(), command.into()), turn)
}

#[derive(Clone, Default)]
pub(crate) struct Tracking(Option<Arc<LocalInput>>);

pub(super) struct LocalInput {
    session: String,
    message: String,
    mobile_command: Option<uuid::Uuid>,
    before: Cursor,
    owner: in_flight::Guard,
    received: Mutex<Option<Received>>,
    interleaves: Mutex<Option<interleaves::Receipts>>,
}

/// The HTTP driver can outlive the future awaiting its response. Only one
/// side may claim the body: the transport, or the caller abandoning the POST.
/// Once the transport wins, even a missing checkpoint is not proof of safety.
#[must_use]
pub(super) struct PendingBody<'a> {
    input: &'a LocalInput,
    turn: &'a str,
    available: Arc<AtomicBool>,
}

impl Drop for PendingBody<'_> {
    fn drop(&mut self) {
        if self.available.swap(false, Ordering::AcqRel) {
            self.input.rejected(self.turn, false);
        }
    }
}

struct Received {
    turn: String,
    revision_supported: bool,
    _guard: in_flight::Recorded,
}

impl Tracking {
    pub(crate) fn new(session: &Session, provider: &str, permit: Option<&Permit>) -> Result<Self> {
        let Some(before) =
            Cursor::for_send(session, provider).map_err(|_| anyhow::anyhow!(UNVERIFIED))?
        else {
            return Ok(Self::default());
        };
        let permit = permit.context(UNVERIFIED)?;
        ensure!(before.scope == permit.scope, UNVERIFIED);
        let message = session.messages.last().context(UNVERIFIED)?;
        ensure!(
            message.role == crate::message::Role::User && !message.id.is_empty(),
            UNVERIFIED
        );
        Ok(Self(Some(Arc::new(LocalInput {
            session: session.id.clone(),
            message: message.id.clone(),
            mobile_command: MOBILE_COMMAND
                .try_with(|(owner, command)| {
                    if owner == &session.id {
                        // A synthetic followup after an early failure is not
                        // the peer's input, even in the same reserved task.
                        command.take().filter(|_| message.display_role.is_none())
                    } else {
                        None
                    }
                })
                .unwrap_or(None),
            before,
            received: Mutex::default(),
            interleaves: Mutex::default(),
            owner: permit.owner.clone(),
        }))))
    }

    pub(crate) fn bind<F: Future>(&self, future: F) -> impl Future<Output = F::Output> + use<F> {
        INPUT.scope(self.clone(), future)
    }

    pub(super) fn current() -> Option<Arc<LocalInput>> {
        // A task outside bind() has no local input by design.
        INPUT.try_with(|input| input.0.clone()).unwrap_or(None)
    }

    pub(crate) fn reply_id(&self, session: &Session) -> Result<Option<String>> {
        let Some(input) = &self.0 else {
            return Ok(None);
        };
        let received = input.received.lock().unwrap_or_else(|e| e.into_inner());
        let turn = &received.as_ref().context(UNVERIFIED)?.turn;
        ensure!(
            session.id == input.session && writable(session) && input.pending(turn),
            UNVERIFIED
        );
        Ok(Some(reply_id(turn)))
    }

    // Persist an exact receipt ID even if we die between the session save and
    // advancing the cursor. Never deduplicate an answer by matching text.
    pub(crate) fn bind_reply(
        &self,
        session: &mut Session,
        generated: String,
        reply: Option<String>,
    ) -> String {
        if let Some(reply) = reply
            && let Some(last) = session.messages.last_mut()
            && last.id == generated
        {
            last.id = reply.clone();
            return reply;
        }
        generated
    }

    pub(crate) fn delivered(self, session: &Session) {
        let Some(input) = self.0 else { return };
        let Some(received) = input
            .received
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        else {
            return;
        };
        let Some(last) = session.messages.last() else {
            return;
        };
        if session.id != input.session
            || !writable(session)
            || !input.pending(&received.turn)
            || (last.id != reply_id(&received.turn)
                && !session.has_omitted_response_after(&last.id))
        {
            return;
        }
        let cursor = Cursor {
            scope: input.before.scope,
            head: received.revision_supported.then(|| Anchor {
                turn_id: received.turn,
                message_id: last.id.clone(),
            }),
            pending: None,
            declined: None,
            fence: None,
            refresh: None,
        };
        if cursor.save(&session.id).is_err() {
            crate::logging::warn(
                "Serverless reply saved but its local revision could not be confirmed",
            );
        }
    }
}

impl LocalInput {
    pub(super) fn mobile_command(&self, session: &str) -> Option<uuid::Uuid> {
        self.mobile_command
            .filter(|_| self.session == session && reopen::native_session(session))
    }

    pub(super) fn owner(&self) -> in_flight::Guard {
        self.owner.clone()
    }

    fn pending(&self, turn: &str) -> bool {
        self.before.in_current_scope(&self.session)
            && self
                .before
                .submitting(&self.message, turn)
                .is_ok_and(|pending| {
                    Cursor::load(&self.session, self.before.scope)
                        .is_ok_and(|current| current == pending)
                })
    }

    pub(super) fn require_revision_support(&self, supported: bool) -> Result<()> {
        ensure!(supported || self.before.head.is_none(), UNVERIFIED);
        Ok(())
    }

    pub(super) fn validate(&self, session: &str, url: &str, grant: &str) -> Result<()> {
        let tenant = grant
            .split_once(':')
            .map(|(tenant, _)| tenant)
            .context(UNVERIFIED)?;
        ensure!(
            session == self.session
                && !tenant.is_empty()
                && self.before.scope == scope(url, tenant, session)
                && Cursor::load(session, self.before.scope)
                    .is_ok_and(|current| current == self.before),
            UNVERIFIED
        );
        Ok(())
    }

    pub(super) fn submit<'a>(
        &'a self,
        post: reqwest::RequestBuilder,
        turn: &'a str,
        request: &impl Serialize,
    ) -> Result<(reqwest::RequestBuilder, PendingBody<'a>)> {
        // Keep the normal fixed-length JSON wire format. Do not hand reqwest
        // a reusable buffer: Stop during DNS/TCP/TLS must be able to revoke it.
        let bytes = serde_json::to_vec(request)?;
        let length = bytes.len();
        let post = self.record_submission(post, turn)?;
        let available = Arc::new(AtomicBool::new(true));
        let guard = PendingBody {
            input: self,
            turn,
            available: available.clone(),
        };
        let body = reqwest::Body::wrap_stream(futures::stream::once(async move {
            if !available.swap(false, Ordering::AcqRel) {
                return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
            }
            Ok(bytes)
        }));
        let post = post
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::CONTENT_LENGTH, length)
            .body(body);
        Ok((post, guard))
    }

    fn record_submission(
        &self,
        post: reqwest::RequestBuilder,
        turn_id: &str,
    ) -> Result<reqwest::RequestBuilder> {
        let cursor = self.before.submitting(&self.message, turn_id)?;
        cursor
            .save(&self.session)
            .map_err(|_| anyhow::anyhow!(UNVERIFIED))?;
        *self.interleaves.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(interleaves::Receipts::new(turn_id));
        Ok(match cursor.head {
            Some(head) => post.header(REVISION, head.turn_id),
            None => post,
        })
    }

    /// A replacement upload requires proof that we retired our exact witness.
    pub(super) fn rejected(&self, turn: &str, conflict: bool) -> bool {
        if !self.pending(turn) {
            return false;
        }
        let mut cursor = self.before.clone();
        if conflict {
            cursor.declined = Some(self.message.clone());
            cursor.refresh = None;
        }
        if cursor.save(&self.session).is_err() {
            crate::logging::warn("Could not clear a declined serverless submission");
            return false;
        }
        true
    }

    pub(super) fn received(
        &self,
        turn: String,
        revision_supported: bool,
        guard: in_flight::Recorded,
    ) {
        *self.received.lock().unwrap_or_else(|e| e.into_inner()) = Some(Received {
            turn,
            revision_supported,
            _guard: guard,
        });
    }
}
