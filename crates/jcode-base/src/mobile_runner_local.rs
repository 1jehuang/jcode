//! Delivers messages the phone sends to sessions that are running on this
//! computer, without moving them to Jcode Cloud.
//!
//! The daemon reports the sessions it currently holds to
//! `/mobile/commands/claim-local` every few seconds. That report is what makes
//! a synced session "live" in the iOS app, and its response carries at most
//! one command for one of those sessions. Messages enter the running session
//! like a prompt typed in its window. Opt-in session actions create a separate
//! idle session. A close asks only the same idle views to detach. Neither is
//! a prompt. Transcripts reach the phone via mobile sync.
//!
//! Nothing here runs unless the user enabled mobile sync on this computer,
//! and `jcode mobile messages off` turns delivery off again.

use super::{LiveAccountUsage, LiveSessionContext, MobileCommand, POLL_INTERVAL, events};
use crate::mobile_sync;
use anyhow::Result;
use serde::ser::SerializeSeq;
use serde::{Deserialize, Serialize, Serializer};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

/// The API accepts at most this many sessions per report.
pub const MAX_REPORTED_SESSIONS: usize = 90;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSession {
    pub session_id: String,
    /// A turn is in flight, so a message is queued behind it.
    pub busy: bool,
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The phone selects an operation, never a directory, command or prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalSessionAction {
    Repo,
    Home,
    Fork,
}

/// Only the daemon knows the resolved directory and the new agent's route.
/// The runner supplies the ID and machine from the completion and its claim.
pub struct FreshSession {
    pub cwd: String,
    pub context: LiveSessionContext,
}

#[derive(Serialize)]
pub(super) struct FreshSessionReceipt<'a> {
    session_id: &'a str,
    machine: &'a str,
    cwd: &'a str,
    busy: bool,
    context: &'a LiveSessionContext,
    supports_images: bool,
    supports_attachment_refs: bool,
    supports_session_actions: bool,
}

impl FreshSession {
    pub(super) fn receipt<'a>(
        &'a self,
        session_id: &'a str,
        machine: &'a str,
    ) -> Option<FreshSessionReceipt<'a>> {
        // The relay counts UTF-16 units. An abbreviated path could refer to
        // another directory, so omit the entire hint rather than truncate.
        self.context.runtime?;
        if self.cwd.is_empty() || self.cwd.contains('\0') || self.cwd.encode_utf16().count() > 1000
        {
            return None;
        }
        Some(FreshSessionReceipt {
            session_id,
            machine,
            cwd: &self.cwd,
            busy: false,
            context: &self.context,
            supports_images: true,
            supports_attachment_refs: true,
            supports_session_actions: true,
        })
    }
}

pub trait LocalSessionActions: Send + Sync {
    /// Return the independent live session ID, not the source ID.
    fn create<'a>(
        &'a self,
        source: &'a str,
        action: LocalSessionAction,
    ) -> BoxFuture<'a, Result<String>>;

    /// Called only immediately after a successful repo/home creation. Opt in
    /// only for the same durable, empty, idle child still in the live report.
    fn fresh_session<'a>(
        &'a self,
        _id: &'a str,
        _machine: &'a str,
    ) -> BoxFuture<'a, Option<FreshSession>> {
        Box::pin(async { None })
    }
}

/// The running daemon's sessions, as seen by the phone.
pub trait LocalSessionHost: Send + Sync + 'static {
    /// Only advertise actions when the host can actually perform them.
    fn session_actions(&self) -> Option<&dyn LocalSessionActions> {
        None
    }
    /// Opaque generation of the currently attached, opted-in views per session.
    /// Missing entries (including all legacy and headless hosts) cannot close.
    fn close_tokens(&self, _sessions: &[LiveSession]) -> HashMap<String, String> {
        HashMap::new()
    }
    /// Must recheck the current generation and idle state before delivery.
    fn close_views(&self, _session: &str, _token: &str, _expires_at_ms: u64) -> Result<()> {
        anyhow::bail!("this computer does not support closing views")
    }
    /// Sessions that can take a message right now.
    fn live_sessions(&self) -> BoxFuture<'_, Vec<LiveSession>>;
    /// Optional display context, only for the sessions that made the report.
    fn live_contexts<'a>(
        &'a self,
        _sessions: &'a [LiveSession],
        _machine: &'a str,
    ) -> BoxFuture<'a, HashMap<String, LiveSessionContext>> {
        Box::pin(async { HashMap::new() })
    }
    /// Machine-wide display data. Never wait for a provider or start a probe.
    fn cached_account_usage(&self) -> LiveAccountUsage {
        LiveAccountUsage::default()
    }
    /// Hand `text` to a live session as a user message. Returns once the
    /// message was accepted (turn started or queued), not when the turn ends.
    fn deliver<'a>(&'a self, session_id: &'a str, text: &'a str) -> BoxFuture<'a, Result<()>>;
    /// A renderer belongs to this prompt, not the live session. Existing hosts
    /// continue to receive their ordinary text or media delivery by default.
    fn deliver_prompt<'a>(
        &'a self,
        session_id: &'a str,
        text: &'a str,
        images: Vec<(String, String)>,
        _inline_html: bool,
    ) -> BoxFuture<'a, Result<()>> {
        self.deliver_images(session_id, text, images)
    }
    /// The queue receipt is separate from the prompt. Hosts without a native
    /// hosted turn (including legacy implementations) need not retain it.
    fn deliver_claimed_prompt<'a>(
        &'a self,
        session_id: &'a str,
        text: &'a str,
        images: Vec<(String, String)>,
        inline_html: bool,
        _command_id: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        self.deliver_prompt(session_id, text, images, inline_html)
    }
    /// Deliver validated SDK media tuples without silently discarding attachments.
    fn deliver_images<'a>(
        &'a self,
        session_id: &'a str,
        text: &'a str,
        images: Vec<(String, String)>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            anyhow::ensure!(
                images.is_empty(),
                "this computer does not support photo or video messages"
            );
            self.deliver(session_id, text).await
        })
    }
}

/// Whether this daemon should accept messages from the phone.
pub fn enabled() -> bool {
    enabled_generation().is_some()
}

fn enabled_generation() -> Option<u64> {
    if super::is_cloud_machine() || mobile_sync::session_source() != "local" {
        return None;
    }
    mobile_sync::phone_messages_generation()
}

fn claim_still_authorized(generation: Option<u64>, base: &str, key: &str) -> bool {
    generation.is_some()
        && generation == enabled_generation()
        && crate::subscription_catalog::configured_api_key().as_deref() == Some(key)
        && crate::subscription_api::configured_api_base() == base
}

/// Busy sessions first, then by id, so the cap never hides an active session
/// and the report is stable between heartbeats.
fn report(sessions: Vec<LiveSession>) -> Vec<LiveSession> {
    let mut unique = std::collections::BTreeMap::<String, bool>::new();
    for session in sessions {
        if mobile_sync::valid_session_id(&session.session_id) {
            unique
                .entry(session.session_id)
                .and_modify(|busy| *busy |= session.busy)
                .or_insert(session.busy);
        }
    }
    let mut sessions: Vec<_> = unique
        .into_iter()
        .map(|(session_id, busy)| LiveSession { session_id, busy })
        .collect();
    sessions.sort_by(|a, b| {
        b.busy
            .cmp(&a.busy)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    sessions.truncate(MAX_REPORTED_SESSIONS);
    sessions
}

// Field order preserves the legacy serde_json map's sorted wire keys.
#[derive(Serialize)]
struct ClaimLocalRequest<'a> {
    machine: &'a str,
    sessions: ClaimLocalSessions<'a>,
    supports_attachment_refs: bool,
    supports_images: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    supports_session_actions: bool,
}

struct ClaimLocalSessions<'a> {
    sessions: &'a [LiveSession],
    contexts: &'a HashMap<String, LiveSessionContext>,
    close_tokens: &'a HashMap<String, String>,
}

#[derive(Serialize)]
struct ClaimLocalSession<'a> {
    busy: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    close_token: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<&'a LiveSessionContext>,
    session_id: &'a str,
}

impl Serialize for ClaimLocalSessions<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(Some(self.sessions.len()))?;
        for session in self.sessions {
            sequence.serialize_element(&ClaimLocalSession {
                busy: session.busy,
                close_token: self
                    .close_tokens
                    .get(&session.session_id)
                    .filter(|token| !session.busy && valid_close_token(token))
                    .map(String::as_str),
                context: self.contexts.get(&session.session_id),
                session_id: &session.session_id,
            })?;
        }
        sequence.end()
    }
}

// Keep the command id available for a failed receipt even for a malformed
// payload. Message commands retain their existing, extensible wire schema.
#[derive(Deserialize)]
struct LocalClaim {
    command: Option<serde_json::Value>,
}

async fn claim_local(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    machine: &str,
    sessions: ClaimLocalSessions<'_>,
    supports_session_actions: bool,
) -> Result<Option<serde_json::Value>> {
    let request = {
        let body = ClaimLocalRequest {
            machine,
            sessions,
            supports_attachment_refs: true,
            supports_images: true,
            supports_session_actions,
        };
        client
            .post(format!("{base}/mobile/commands/claim-local"))
            .bearer_auth(key)
            .json(&body)
            .timeout(Duration::from_secs(30))
    };
    let response = request.send().await?;
    if !response.status().is_success() {
        anyhow::bail!("claim-local returned {}", response.status());
    }
    Ok(response.json::<LocalClaim>().await?.command)
}

fn validate_action(command: &serde_json::Value, extra: &[&str]) -> Result<()> {
    // Only queue metadata is permitted alongside an empty payload. Reject
    // even whitespace, a path, or an unrecognized argument rather than
    // silently treating a malformed request as a successful action.
    const FIELDS: &[&str] = &[
        "command_id",
        "kind",
        "session_id",
        "text",
        "images",
        "target",
        "status",
        "result_session_id",
        "error",
        "created_at",
        "claimed_at",
        "finished_at",
    ];
    anyhow::ensure!(
        command["text"] == ""
            && command["images"].as_array().is_some_and(Vec::is_empty)
            && command.get("target").is_none_or(|target| target == "local")
            && command.as_object().is_some_and(|fields| fields
                .keys()
                .all(|key| { FIELDS.contains(&key.as_str()) || extra.contains(&key.as_str()) })),
        "invalid local session action payload"
    );
    Ok(())
}

fn action_kind(command: &serde_json::Value) -> Result<LocalSessionAction> {
    let action = match command["kind"].as_str() {
        Some("local_repo") => LocalSessionAction::Repo,
        Some("local_home") => LocalSessionAction::Home,
        Some("local_fork") => LocalSessionAction::Fork,
        _ => anyhow::bail!("unsupported local session action"),
    };
    validate_action(command, &[])?;
    Ok(action)
}

fn valid_close_token(token: &str) -> bool {
    token.len() == 32
        && token
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
}

fn close_deadline(
    command: &serde_json::Value,
    session: &LiveSession,
    token: &str,
    now_ms: u64,
) -> Result<u64> {
    validate_action(command, &["close_token", "expires_at_ms"])?;
    let expires = command["expires_at_ms"].as_u64().unwrap_or(0);
    anyhow::ensure!(
        command["kind"] == "local_close"
            && command["target"] == "local"
            && command["status"] == "running"
            && command["session_id"] == session.session_id
            && !session.busy
            && valid_close_token(token)
            && command["close_token"] == token
            && (1..=15_000).contains(&expires.saturating_sub(now_ms)),
        "expired or mismatched computer view"
    );
    Ok(expires)
}

/// Report live sessions and deliver at most one command. Returns whether a
/// command was claimed.
pub async fn run_local_once(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    machine: &str,
    host: &dyn LocalSessionHost,
) -> Result<bool> {
    poll_generation(client, base, key, machine, host, enabled_generation()).await
}

async fn poll_generation(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    machine: &str,
    host: &dyn LocalSessionHost,
    generation: Option<u64>,
) -> Result<bool> {
    let sessions = report(host.live_sessions().await);
    if sessions.is_empty() {
        // Nothing can be live, so there is nothing to report or claim.
        return Ok(false);
    }
    let mut contexts = host.live_contexts(&sessions, machine).await;
    // The inventory belongs to this computer, not to each session. Use the
    // first context actually going on the wire, never HashMap iteration order.
    for session in &sessions {
        if let Some(context) = contexts.get_mut(&session.session_id) {
            context.account_usage = host.cached_account_usage();
            break;
        }
    }
    let actions = host.session_actions();
    let close_tokens = host.close_tokens(&sessions);
    let Some(command) = claim_local(
        client,
        base,
        key,
        machine,
        ClaimLocalSessions {
            sessions: &sessions,
            contexts: &contexts,
            close_tokens: &close_tokens,
        },
        actions.is_some(),
    )
    .await?
    else {
        return Ok(false);
    };
    let command_id = command["command_id"]
        .as_str()
        .filter(|id| mobile_sync::valid_session_id(id) && !matches!(*id, "." | ".."))
        .ok_or_else(|| anyhow::anyhow!("invalid local command id"))?
        .to_owned();
    let mut fresh = None;
    let outcome: Result<String> = async {
        if command["kind"] == "local_close" {
            let session = sessions
                .iter()
                .find(|s| command["session_id"] == s.session_id)
                .ok_or_else(|| anyhow::anyhow!("that session is not running on this computer"))?;
            let token = close_tokens
                .get(&session.session_id)
                .ok_or_else(|| anyhow::anyhow!("no computer views to close"))?;
            // The account or opt-in can change while the heartbeat is in flight.
            anyhow::ensure!(
                claim_still_authorized(generation, base, key),
                "phone close is no longer enabled for this account"
            );
            let expires = close_deadline(
                &command,
                session,
                token,
                chrono::Utc::now().timestamp_millis() as u64,
            )?;
            host.close_views(&session.session_id, token, expires)?;
            return Ok(session.session_id.clone());
        }
        let action = if command["kind"] == "message" {
            None
        } else {
            let actions = actions.ok_or_else(|| {
                anyhow::anyhow!("this computer only accepts messages for running sessions")
            })?;
            Some((actions, action_kind(&command)?))
        };
        let session_id = sessions
            .iter()
            .find(|session| command["session_id"] == session.session_id)
            .map(|session| session.session_id.as_str())
            .ok_or_else(|| anyhow::anyhow!("that session is not running on this computer"))?;
        if let Some((actions, action)) = action {
            let id = actions.create(session_id, action).await?;
            anyhow::ensure!(
                mobile_sync::valid_session_id(&id) && !sessions.iter().any(|s| s.session_id == id),
                "this computer did not create a new session"
            );
            if matches!(action, LocalSessionAction::Repo | LocalSessionAction::Home)
                && generation.is_some()
            {
                fresh = actions.fresh_session(&id, machine).await;
            }
            return Ok(id);
        }
        let command: MobileCommand = serde_json::from_value(command)
            .map_err(|_| anyhow::anyhow!("invalid message payload"))?;
        let images = command.resolved_images(client, base, key).await?;
        if command.text.trim().is_empty() && images.is_empty() {
            anyhow::bail!("empty message");
        }
        host.deliver_claimed_prompt(
            session_id,
            &command.text,
            images,
            command.supports_inline_html,
            &command_id,
        )
        .await?;
        Ok(session_id.to_string())
    }
    .await;
    if let Err(error) = &outcome {
        // The error text is ours, never the message content.
        crate::logging::warn(&format!("phone command was not delivered: {error:#}"));
    }
    // A slow setup or context probe may outlive the original account or
    // opt-in. Fall back to the original receipt, never a second POST.
    let fresh = fresh
        .as_ref()
        .filter(|_| claim_still_authorized(generation, base, key))
        .map(|info| (machine, info));
    super::complete(client, base, key, &command_id, &outcome, fresh).await?;
    Ok(true)
}

async fn wait_for_claim(wakeups: &mut events::Wakeups, delay: Duration) {
    // claim-local only updates existing rows. A freshly created child's first
    // heartbeat can beat its upload. Recheck on ACK, never during backoff.
    tokio::select! {
        _ = wakeups.wait(delay) => {}
        _ = mobile_sync::LOCAL_PHONE_SESSION_UPLOADED.notified(), if delay == POLL_INTERVAL => {}
    }
}

/// Background loop for the daemon on the user's own computer.
pub fn spawn_local_runner(host: Arc<dyn LocalSessionHost>) {
    if super::is_cloud_machine() {
        return;
    }
    tokio::spawn(async move {
        let client = mobile_sync::daemon_http_client();
        let machine = mobile_sync::machine_name();
        // Created on first use so a daemon without mobile sync opens no socket.
        let mut wakeups: Option<events::Wakeups> = None;
        loop {
            // Reuse this read for the claim. Do not reread the entire sync
            // state on every heartbeat just to support occasional actions.
            let generation = enabled_generation();
            if generation.is_none() {
                wakeups = None;
                tokio::time::sleep(Duration::from_secs(15)).await;
                continue;
            }
            let Some(key) = crate::subscription_catalog::configured_api_key() else {
                wakeups = None;
                tokio::time::sleep(Duration::from_secs(15)).await;
                continue;
            };
            let base = crate::subscription_api::configured_api_base();
            let delay =
                match poll_generation(&client, &base, &key, &machine, host.as_ref(), generation)
                    .await
                {
                    Ok(true) => continue,
                    Ok(false) => POLL_INTERVAL,
                    Err(error) => {
                        crate::logging::debug(&format!("phone message poll failed: {error:#}"));
                        Duration::from_secs(20)
                    }
                };
            wait_for_claim(wakeups.get_or_insert_with(events::spawn), delay).await;
        }
    });
}

#[cfg(test)]
#[path = "mobile_runner_local_tests.rs"]
mod tests;
