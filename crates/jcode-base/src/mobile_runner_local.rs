//! Delivers messages the phone sends to sessions that are running on this
//! computer, without moving them to Jcode Cloud.
//!
//! The daemon reports the sessions it currently holds to
//! `/mobile/commands/claim-local` every few seconds. That report is what makes
//! a synced session "live" in the iOS app, and its response carries at most
//! one queued `message` command for one of those sessions. The message is
//! handed to the running session exactly like a prompt typed in its window,
//! and the resulting transcript reaches the phone through mobile sync.
//!
//! Nothing here runs unless the user enabled mobile sync on this computer,
//! and `jcode mobile messages off` turns delivery off again.

use super::{
    ClaimResponse, LiveAccountUsage, LiveSessionContext, MobileCommand, POLL_INTERVAL, events,
};
use crate::mobile_sync;
use anyhow::Result;
use serde::ser::SerializeSeq;
use serde::{Serialize, Serializer};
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

/// The running daemon's sessions, as seen by the phone.
pub trait LocalSessionHost: Send + Sync + 'static {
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
    if super::is_cloud_machine() || mobile_sync::session_source() != "local" {
        return false;
    }
    let state = mobile_sync::load_state();
    state.enabled && !state.phone_messages_off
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
    supports_images: bool,
}

struct ClaimLocalSessions<'a> {
    sessions: &'a [LiveSession],
    contexts: &'a HashMap<String, LiveSessionContext>,
}

#[derive(Serialize)]
struct ClaimLocalSession<'a> {
    busy: bool,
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
                context: self.contexts.get(&session.session_id),
                session_id: &session.session_id,
            })?;
        }
        sequence.end()
    }
}

async fn claim_local(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    machine: &str,
    sessions: &[LiveSession],
    contexts: &HashMap<String, LiveSessionContext>,
) -> Result<Option<MobileCommand>> {
    let request = {
        let body = ClaimLocalRequest {
            machine,
            sessions: ClaimLocalSessions { sessions, contexts },
            supports_images: true,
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
    Ok(response.json::<ClaimResponse>().await?.command)
}

/// Report live sessions and deliver at most one message. Returns whether a
/// message was claimed.
pub async fn run_local_once(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    machine: &str,
    host: &dyn LocalSessionHost,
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
    let Some(command) = claim_local(client, base, key, machine, &sessions, &contexts).await? else {
        return Ok(false);
    };
    let outcome: Result<String> = async {
        if command.kind != "message" {
            anyhow::bail!("this computer only accepts messages for running sessions");
        }
        let session_id = command
            .session_id
            .as_deref()
            .filter(|id| sessions.iter().any(|session| session.session_id == *id))
            .ok_or_else(|| anyhow::anyhow!("that session is not running on this computer"))?;
        let images = command.validated_images()?;
        if command.text.trim().is_empty() && images.is_empty() {
            anyhow::bail!("empty message");
        }
        host.deliver_images(session_id, &command.text, images)
            .await?;
        Ok(session_id.to_string())
    }
    .await;
    if let Err(error) = &outcome {
        // The error text is ours, never the message content.
        crate::logging::warn(&format!("phone message was not delivered: {error:#}"));
    }
    super::complete(client, base, key, &command.command_id, &outcome).await?;
    Ok(true)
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
            if !enabled() {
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
            let delay = match run_local_once(&client, &base, &key, &machine, host.as_ref()).await {
                Ok(true) => continue,
                Ok(false) => POLL_INTERVAL,
                Err(error) => {
                    crate::logging::debug(&format!("phone message poll failed: {error:#}"));
                    Duration::from_secs(20)
                }
            };
            wakeups.get_or_insert_with(events::spawn).wait(delay).await;
        }
    });
}

#[cfg(test)]
#[path = "mobile_runner_local_tests.rs"]
mod tests;
