//! Interactive tool approvals for opted-in daemon clients.
//!
//! Jcode historically executed tools unattended: the daemon owns the agent
//! loop, and no client was ever in the loop. The Harness API exposes a
//! `permissions` capability, so a client that renders approval cards needs a
//! way to pause a tool call and answer it.
//!
//! This broker is the daemon half of that contract:
//!
//! - a client opts in with `enable_permissions`, registering its event channel
//!   for one session;
//! - [`require`] is awaited by the tool registry before a call executes. With
//!   no registered client for the session it returns immediately, preserving
//!   the historical unattended behaviour;
//! - the prompt is sent as a [`ServerEvent::PermissionRequest`] on the client's
//!   own event channel, and the answer arrives as
//!   [`crate::protocol::Request::PermissionResponse`] on the same connection.
//!
//! Decisions are per call. `AllowAlways` additionally remembers the tool name
//! for that session, so a client's "always allow" behaves like the approval
//! memory users expect instead of prompting on every call.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};

use crate::protocol::ServerEvent;

/// How long a tool call waits for a human decision before it is refused.
///
/// Long enough that a user can step away from the app, short enough that an
/// abandoned prompt cannot pin a session forever.
pub const PROMPT_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// What a client decided for one tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    /// Run this call.
    Allow,
    /// Run this call and every later call to the same tool in this session.
    AllowAlways,
    /// Refuse this call; the agent sees a tool error and continues.
    Deny,
}

struct Registration {
    connection_id: String,
    sender: mpsc::UnboundedSender<ServerEvent>,
}

struct Waiter {
    session_id: String,
    tool: String,
    sender: oneshot::Sender<Approval>,
}

#[derive(Default)]
struct Broker {
    registrations: HashMap<String, Registration>,
    waiters: HashMap<String, Waiter>,
    always_allowed: HashMap<String, HashSet<String>>,
    next_request: u64,
}

fn broker() -> MutexGuard<'static, Broker> {
    static BROKER: OnceLock<Mutex<Broker>> = OnceLock::new();
    BROKER
        .get_or_init(|| Mutex::new(Broker::default()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Route this connection's tool approvals and permission prompts.
pub fn register(session_id: &str, connection_id: &str, sender: mpsc::UnboundedSender<ServerEvent>) {
    let mut broker = broker();
    broker.registrations.insert(
        session_id.to_owned(),
        Registration {
            connection_id: connection_id.to_owned(),
            sender,
        },
    );
}

/// Stop routing approvals for this connection.
///
/// A newer connection that took over the same session keeps its registration.
/// Pending prompts for the session are dropped, which wakes their callers with
/// a refusal instead of leaving the turn blocked.
pub fn unregister(session_id: &str, connection_id: &str) {
    let mut broker = broker();
    let owned = broker
        .registrations
        .get(session_id)
        .is_some_and(|registration| registration.connection_id == connection_id);
    if !owned {
        return;
    }
    broker.registrations.remove(session_id);
    broker.always_allowed.remove(session_id);
    broker
        .waiters
        .retain(|_, waiter| waiter.session_id != session_id);
}

/// Drop every session registration owned by a disconnecting connection.
///
/// A connection can switch sessions during its life (attach, resume, split), so
/// cleanup is keyed by the connection rather than any single session id.
pub fn unregister_connection(connection_id: &str) {
    let mut broker = broker();
    broker
        .registrations
        .retain(|_, registration| registration.connection_id != connection_id);
    let registered: HashSet<String> = broker.registrations.keys().cloned().collect();
    let orphaned: Vec<String> = broker
        .waiters
        .iter()
        .filter(|(_, waiter)| !registered.contains(&waiter.session_id))
        .map(|(request_id, _)| request_id.clone())
        .collect();
    for request_id in orphaned {
        broker.waiters.remove(&request_id);
    }
    broker
        .always_allowed
        .retain(|session, _| registered.contains(session));
}

/// Answer a pending prompt. Returns `false` when the request is unknown, which
/// happens after a timeout, a disconnect, or a duplicate answer.
pub fn resolve(request_id: &str, approval: Approval) -> bool {
    let waiter = {
        let mut broker = broker();
        let Some(waiter) = broker.waiters.remove(request_id) else {
            return false;
        };
        if approval == Approval::AllowAlways {
            broker
                .always_allowed
                .entry(waiter.session_id.clone())
                .or_default()
                .insert(waiter.tool.clone());
        }
        waiter
    };
    waiter.sender.send(approval).is_ok()
}

/// Whether a connection asked for approvals on this session.
pub fn is_registered(session_id: &str) -> bool {
    broker().registrations.contains_key(session_id)
}

/// Ask the client whether this tool call may run.
///
/// Returns `Ok(())` when the call may proceed. Without a registered client the
/// call proceeds immediately, which keeps TUI, ACP, and headless runs
/// unchanged.
pub async fn require(session_id: &str, tool: &str, description: &str) -> Result<(), String> {
    let (request_id, receiver) = {
        let mut broker = broker();
        let Some(registration) = broker.registrations.get(session_id) else {
            return Ok(());
        };
        if broker
            .always_allowed
            .get(session_id)
            .is_some_and(|allowed| allowed.contains(tool))
        {
            return Ok(());
        }
        let sender = registration.sender.clone();
        broker.next_request = broker.next_request.wrapping_add(1);
        let request_id = crate::id::new_id(&format!("perm{}", broker.next_request));
        let (decision_tx, receiver) = oneshot::channel();
        let prompt = ServerEvent::PermissionRequest {
            request_id: request_id.clone(),
            name: tool.to_owned(),
            description: description.to_owned(),
        };
        if sender.send(prompt).is_err() {
            broker.registrations.remove(session_id);
            return Ok(());
        }
        broker.waiters.insert(
            request_id.clone(),
            Waiter {
                session_id: session_id.to_owned(),
                tool: tool.to_owned(),
                sender: decision_tx,
            },
        );
        (request_id, receiver)
    };

    match tokio::time::timeout(PROMPT_TIMEOUT, receiver).await {
        Ok(Ok(Approval::Allow) | Ok(Approval::AllowAlways)) => Ok(()),
        Ok(Ok(Approval::Deny)) => Err(format!(
            "Tool `{tool}` was denied by the user. Do not retry it; ask what to do instead."
        )),
        Ok(Err(_)) => Err(format!(
            "Tool `{tool}` was not approved: the permission prompt was cancelled."
        )),
        Err(_) => {
            let mut broker = broker();
            broker.waiters.remove(&request_id);
            Err(format!(
                "Tool `{tool}` was not approved: the permission prompt timed out after {} minutes.",
                PROMPT_TIMEOUT.as_secs() / 60
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt_event(event: ServerEvent) -> Option<(String, String, String)> {
        match event {
            ServerEvent::PermissionRequest {
                request_id,
                name,
                description,
            } => Some((request_id, name, description)),
            _ => None,
        }
    }

    #[tokio::test]
    async fn sessions_without_a_registered_client_run_unattended() {
        let result = require("session-quiet", "bash", "run tests").await;
        assert!(result.is_ok(), "unregistered sessions must not block");
    }

    #[tokio::test]
    async fn a_registered_client_is_asked_and_can_deny() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        register("session-ask", "conn-a", tx);

        let pending =
            tokio::spawn(async move { require("session-ask", "bash", "run rm -rf").await });
        let (request_id, name, description) =
            prompt_event(rx.recv().await.expect("prompt")).expect("permission request");
        assert_eq!(name, "bash");
        assert_eq!(description, "run rm -rf");
        assert!(resolve(&request_id, Approval::Deny));
        let error = pending.await.expect("join").expect_err("denied call");
        assert!(error.contains("denied by the user"), "{error}");

        unregister("session-ask", "conn-a");
    }

    #[tokio::test]
    async fn always_allow_is_remembered_for_the_session_only() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        register("session-always", "conn-a", tx);

        let pending =
            tokio::spawn(async move { require("session-always", "read", "read a file").await });
        let (request_id, _, _) = prompt_event(rx.recv().await.expect("prompt")).expect("request");
        assert!(resolve(&request_id, Approval::AllowAlways));
        pending.await.expect("join").expect("allowed");

        // The next call to the same tool does not prompt.
        require("session-always", "read", "read another file")
            .await
            .expect("remembered approval");
        assert!(
            rx.try_recv().is_err(),
            "no second prompt for an always-allowed tool"
        );

        // A different tool still prompts.
        let pending =
            tokio::spawn(async move { require("session-always", "write", "write a file").await });
        let (request_id, _, _) = prompt_event(rx.recv().await.expect("prompt")).expect("request");
        assert!(resolve(&request_id, Approval::Allow));
        pending.await.expect("join").expect("allowed");

        unregister("session-always", "conn-a");
        assert!(!is_registered("session-always"));
    }

    #[tokio::test]
    async fn disconnecting_the_owner_cancels_pending_prompts() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        register("session-drop", "conn-a", tx);
        let pending = tokio::spawn(async move { require("session-drop", "bash", "run").await });
        let _ = prompt_event(rx.recv().await.expect("prompt")).expect("request");
        unregister("session-drop", "conn-a");
        let error = pending.await.expect("join").expect_err("cancelled");
        assert!(error.contains("cancelled"), "{error}");
    }

    #[tokio::test]
    async fn a_newer_connection_takes_over_the_session() {
        let (first_tx, _first_rx) = mpsc::unbounded_channel();
        let (second_tx, mut second_rx) = mpsc::unbounded_channel();
        register("session-takeover", "conn-a", first_tx);
        register("session-takeover", "conn-b", second_tx);

        let pending = tokio::spawn(async move { require("session-takeover", "bash", "run").await });
        let (request_id, _, _) =
            prompt_event(second_rx.recv().await.expect("prompt")).expect("request");
        assert!(resolve(&request_id, Approval::Allow));
        pending.await.expect("join").expect("allowed");

        // The old connection no longer owns the session.
        unregister("session-takeover", "conn-a");
        assert!(is_registered("session-takeover"));
        unregister("session-takeover", "conn-b");
        assert!(!is_registered("session-takeover"));
    }
}
