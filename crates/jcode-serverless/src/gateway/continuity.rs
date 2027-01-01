//! Native continuation is not a Cloud import. The checkpoint identifies the
//! last attempt, the transcript identifies the committed reply. Neither a
//! laptop heartbeat nor a client-uploaded blob can stand in for either one.
use super::TenantContext;
use super::{TurnCheckpoint, turns::StoredTranscript, valid_session_id};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

pub(super) mod inbox;
mod observe;
pub(super) mod phone;
pub(super) mod receipts;
mod submit;
pub(super) use submit::{Base, admit, message};
#[cfg(test)]
mod tests;
pub(super) use observe::{Viewer, lease_held, observe};

const LEGACY_WINDOW: usize = 32;
// Independent of the visible commit tail. Even failed turns and turns that
// never returned a receipt can have side effects. Keep the last 64 UUIDs.
const MAX_ATTEMPTS: usize = 64;

pub(super) fn native_id(id: &str) -> bool {
    id.strip_prefix("session_")
        .is_some_and(|tail| !tail.is_empty() && !tail.starts_with("exec-"))
        && valid_session_id(id)
}

pub(super) fn uuid(id: &str) -> bool {
    id.len() == 36 && uuid::Uuid::parse_str(id).is_ok()
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[expect(
    clippy::enum_variant_names,
    reason = "the variant mirrors the wire's unknown_outcome reason, not the enum name"
)]
pub(super) enum Outcome {
    Executing,
    Committed,
    Failed,
    UnknownOutcome,
}

impl Outcome {
    pub(super) fn failure(error: &anyhow::Error) -> Self {
        use jcode_provider_core::recovery::{TurnStop, turn_stop};

        // Reverse inference can lose its receipt without a local tool error.
        // Match the wire's strongest stop across wrappers: reopening must not
        // turn an uncertain dispatch into an ordinary, acknowledged failure.
        if error.is::<jcode_tool_types::UnknownToolOutcome>() {
            return Self::UnknownOutcome;
        }
        let detail = format!("{error:#}");
        if turn_stop(&detail) == Some(TurnStop::Unknown)
            || super::turns::escaped_worker_loss(&detail)
        {
            Self::UnknownOutcome
        } else {
            Self::Failed
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Seal {
    turn_id: String,
    outcome: Outcome,
}

impl Seal {
    pub(super) fn new(cp: &TurnCheckpoint, outcome: Outcome) -> Option<Self> {
        let id = cp.pending_turn_id.as_deref()?;
        (native_id(&cp.session_id) && uuid(id)).then(|| Self {
            turn_id: id.into(),
            outcome,
        })
    }
}

/// Identities only. Correspond one-for-one to the tail of StoredTranscript.turns.
/// An unidentifiable turn breaks the chain rather than bridging it by text.
#[derive(Deserialize, Serialize)]
pub(super) struct Commit {
    pub(super) turn_id: String,
    pub(super) mobile: bool,
}

pub(super) fn record(saved: &mut StoredTranscript, cp: &TurnCheckpoint, mobile: bool) {
    let Some(seal) = Seal::new(cp, Outcome::Committed) else {
        saved.native_commits.clear();
        return;
    };
    let commits = &mut saved.native_commits;
    if commits.len() > saved.turns.len()
        || commits
            .last()
            .is_some_and(|c| Some(&c.turn_id) != saved.last_turn_id.as_ref())
    {
        commits.clear();
    }
    commits.push(Commit {
        turn_id: seal.turn_id,
        mobile,
    });
    // Never evict the desktop boundary (or an already synced phone turn)
    // while more phone replies are arriving. Once a desktop commits, older
    // anchors can no longer advance across it. Keep the legacy tail as well.
    if commits.len() > LEGACY_WINDOW
        && let Some(desktop) = commits.iter().rposition(|c| !c.mobile)
    {
        commits.drain(..desktop.min(commits.len() - LEGACY_WINDOW));
    }
}

fn checkpoint(ctx: &TenantContext, id: &str) -> Result<Option<TurnCheckpoint>> {
    ensure!(valid_session_id(id), "invalid session");
    let Some(raw) = ctx
        .store()
        .read_optional(format!("sessions/{id}.checkpoint.json"))?
    else {
        return Ok(None);
    };
    let cp: TurnCheckpoint = serde_json::from_slice(&raw)?;
    ensure!(
        cp.tenant_id == ctx.tenant_id().as_key() && cp.session_id == id,
        "wrong checkpoint scope"
    );
    Ok(Some(cp))
}

/// Read once under the turn lease. Return the old checkpoint for native
/// continuation checks and the IDs to include in the next atomic write.
/// A rejected submission never consumes an ID. A resume must still present
/// its one-use handoff proof to the lease before it can run.
pub(super) fn prepare_attempt(
    ctx: &TenantContext,
    id: &str,
    token: &str,
    resume: bool,
) -> Result<(Option<TurnCheckpoint>, Vec<String>)> {
    // Opaque worker sessions do not gain chat continuity, but a matching
    // device grant with a turn UUID still needs a durable duplicate fence.
    let worker = ctx.grant_provider.as_deref() == Some("worker") && uuid(token);
    if !worker && !native_id(id) && !super::valid_mobile_id(id) {
        return Ok((None, Vec::new()));
    }
    let previous = checkpoint(ctx, id)?;
    let mut ids = Vec::new();
    if let Some(cp) = previous.as_ref() {
        // Admission must still be able to check the latest attempted ID
        // on the *old* checkpoint, before appending this request's ID.
        ids.clone_from(&cp.recent_attempt_ids);
        ensure!(
            ids.len() <= MAX_ATTEMPTS && ids.iter().all(|id| uuid(id)),
            "invalid attempt history"
        );
        // Older writers have only the pending ID or the final seal.
        for prior in [
            cp.pending_turn_id.as_deref(),
            cp.continuity.as_ref().map(|s| s.turn_id.as_str()),
        ]
        .into_iter()
        .flatten()
        {
            if uuid(prior) && !ids.iter().any(|id| id.eq_ignore_ascii_case(prior)) {
                ids.push(prior.into());
            }
        }
    }
    if uuid(token) {
        if ids.iter().any(|id| id.eq_ignore_ascii_case(token)) {
            ensure!(resume, "duplicate attempt");
        } else {
            ids.push(token.into());
        }
    }
    ids.drain(..ids.len().saturating_sub(MAX_ATTEMPTS));
    Ok((previous, ids))
}

fn pending_turn(cp: &TurnCheckpoint) -> Option<&str> {
    cp.pending_turn_id.as_deref().or_else(|| {
        cp.continuity
            .as_ref()
            .filter(|s| s.outcome == Outcome::Executing)
            .map(|s| s.turn_id.as_str())
    })
}

/// A live predecessor can own a consumed resume even when boot replay is
/// disabled. Only an exact pending identity under an exclusive lease counts.
#[cfg(target_os = "linux")]
pub(super) fn pending_elsewhere(ctx: &TenantContext, id: &str, turn: &str) -> Result<bool> {
    if !native_id(id) && !super::valid_mobile_id(id) {
        return Ok(false);
    }
    Ok(
        checkpoint(ctx, id)?.as_ref().and_then(pending_turn) == Some(turn)
            && observe::other_owner(ctx, id)?,
    )
}

fn revision(saved: &StoredTranscript) -> Result<Option<&str>> {
    let commits = &saved.native_commits;
    let Some(last) = commits.last() else {
        return Ok(None);
    };
    let mut unique = std::collections::HashSet::new();
    ensure!(
        commits.len() <= saved.turns.len()
            && (commits.len() <= LEGACY_WINDOW || commits[1..].iter().all(|c| c.mobile))
            && saved.last_turn_id.as_ref() == Some(&last.turn_id)
            && commits.iter().all(|c| {
                c.turn_id.len() == 36
                    && uuid::Uuid::parse_str(&c.turn_id).is_ok_and(|id| unique.insert(id))
            }),
        "invalid receipt chain"
    );
    Ok(Some(&last.turn_id))
}

/// An older relay may name a stale turn to cancel before taking the lease.
/// Reject a duplicate or a missing phone revision *before* signalling Stop.
/// This read is not admission. `admit` repeats the checks under the lease.
pub(super) fn can_supersede(ctx: &TenantContext, id: &str, token: &str) -> bool {
    if prepare_attempt(ctx, id, token, false).is_err() {
        return false;
    }
    if !native_id(id) {
        return true;
    }
    let Ok(saved) = super::turns::load_transcript(ctx, id) else {
        return false;
    };
    revision(&saved).is_ok()
        && !saved
            .native_commits
            .iter()
            .any(|c| c.turn_id.eq_ignore_ascii_case(token))
        && !saved.native_commits.last().is_some_and(|c| c.mobile)
}

/// Call under the lease after the named executor stopped. A stale-owner
/// header is never acknowledgement of missing or interrupted work.
pub(super) fn unresolved_attempt(cp: &TurnCheckpoint) -> bool {
    cp.in_flight
        || cp.pending_dispatch.is_some()
        || cp.pending_turn_id.is_some()
        || cp.continuity.as_ref().is_some_and(|seal| {
            matches!(seal.outcome, Outcome::UnknownOutcome | Outcome::Executing)
        })
}

/// This check is repeated under the turn lease. A completed transcript on
/// disk does not imply that the latest attempted turn succeeded.
fn blocked(
    cp: &TurnCheckpoint,
    saved: &StoredTranscript,
    revision: Option<&str>,
) -> Option<&'static str> {
    if cp.in_flight || cp.pending_dispatch.is_some() || cp.pending_turn_id.is_some() {
        return Some("interrupted");
    }
    let Some(seal) = &cp.continuity else {
        return Some("legacy");
    };
    match seal.outcome {
        Outcome::UnknownOutcome => return Some("unknown_outcome"),
        Outcome::Failed => return Some("failed"),
        Outcome::Committed if Some(seal.turn_id.as_str()) == revision => (),
        _ => return Some("interrupted"),
    }
    if !phone_provider(cp) || saved.context.as_ref().is_none_or(|c| c.history.is_empty()) {
        return Some("unsupported");
    }
    None
}

fn phone_provider(cp: &TurnCheckpoint) -> bool {
    matches!(cp.provider.as_str(), "openai" | "anthropic")
        && !cp.context.as_ref().is_some_and(|c| {
            c.inference_binding.is_some()
                || c.worker_owns_loop
                || c.worker_handles_tools
                || c.jarvis.is_some()
        })
}

/// A stopped attempt can be the precondition for *new input*, never the
/// history revision, a retry or an acknowledgement of a tool's effects.
/// The observer excludes live owners and handoffs. Admission repeats this
/// under the exclusive lease, after checking the handoff and replay fences.
fn stopped_attempt<'a>(cp: &'a TurnCheckpoint, saved: &StoredTranscript) -> Option<&'a str> {
    if !phone_provider(cp) || cp.pending_dispatch.is_some() || cp.grant_provider.is_some() {
        return None;
    }
    let turn = if cp.in_flight {
        observe::review_candidate(cp)?
    } else {
        let seal = cp.continuity.as_ref()?;
        if cp.pending_turn_id.is_some()
            || !matches!(seal.outcome, Outcome::Failed | Outcome::UnknownOutcome)
        {
            return None;
        }
        &seal.turn_id
    };
    // A first attempt may have failed before there was any commit. Never
    // confuse an incomplete or unanchored existing transcript with that case.
    let history = if saved.turns.is_empty() {
        saved.last_turn_id.is_none() && saved.context.is_none()
    } else {
        !saved.native_commits.is_empty()
            && saved
                .context
                .as_ref()
                .is_some_and(|c| !c.history.is_empty())
    };
    (history
        && uuid(turn)
        && !saved
            .native_commits
            .iter()
            .any(|c| c.turn_id.eq_ignore_ascii_case(turn)))
    .then_some(turn)
}
