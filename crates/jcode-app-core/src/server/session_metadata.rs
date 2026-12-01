//! Purpose: Bind internal typed metadata commands to the daemon's canonical attached session.
//! Invariants: Same-user Unix peer authentication precedes stream splitting; connection, registry and Agent identities stay bound through synchronous commit; client claims never grant authority and unsupported platforms remain unavailable.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/server/session_metadata.rs
//! ├── crates/jcode-app-core/src/agent.rs
//! ├── crates/jcode-app-core/src/agent/metadata_commands.rs
//! ├── crates/jcode-app-core/src/server/client_lifecycle.rs
//! ├── crates/jcode-app-core/src/server/debug.rs
//! ├── crates/jcode-app-core/src/server/session_manager.rs
//! ├── crates/jcode-app-core/src/session_commands/mod.rs
//! ├── crates/jcode-base/src/session_list_cache.rs
//! ├── crates/jcode-base/src/transport/mod.rs
//! ├── crates/jcode-protocol/src/command/mod.rs
//! ├── external: anyhow [runtime]
//! ├── external: libc [runtime]
//! ├── external: serde_json [runtime]
//! ├── external: std [runtime]
//! ├── external: tokio [runtime]
//! └── external: uuid [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/server/session_metadata.rs
//! └── crates/jcode-app-core/src/server/client_lifecycle.rs

use super::{ClientConnectionInfo, SessionAgents};
use crate::agent::Agent;
use crate::protocol::command::{
    AuthorityId, CommandInvocation, CommandOutcome, CommandTarget, SessionId,
};
use crate::session_commands::{
    METADATA_CAPABILITY, MetadataAuthorityContext, metadata_descriptors,
};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use tokio::sync::{Mutex, RwLock};

/// Available only after the OS has identified this connection's local user.
/// Keep unsupported platforms unavailable until their pipe identity is checked.
pub(super) struct MetadataPeer(bool);

impl MetadataPeer {
    pub(super) fn authenticate(stream: &crate::transport::Stream) -> Self {
        #[cfg(unix)]
        {
            Self(
                stream
                    .peer_cred()
                    .is_ok_and(|peer| peer.uid() == unsafe { libc::geteuid() }),
            )
        }
        #[cfg(not(unix))]
        {
            let _ = stream;
            Self(false)
        }
    }
}

// Ephemeral daemon identity, never a filesystem path or a durable replay key.
// Every listener served by this process belongs to the same local authority.
static AUTHORITY: LazyLock<AuthorityId> =
    LazyLock::new(|| AuthorityId(format!("daemon:{}", uuid::Uuid::new_v4())));

pub(super) struct AttachedMetadataContext<'a> {
    pub peer: &'a MetadataPeer,
    pub subscribed: bool,
    pub connection_id: &'a str,
    pub session_id: &'a str,
    pub agent: &'a Arc<Mutex<Agent>>,
    pub sessions: &'a SessionAgents,
    pub connections: &'a Arc<RwLock<HashMap<String, ClientConnectionInfo>>>,
}

pub(super) fn handles(command: &str) -> bool {
    matches!(
        command,
        "session_metadata_inspect" | "session_metadata_invoke"
    )
}

/// Transitional internal RuntimeCommand adapter. It neither promotes native
/// aliases nor promises durable idempotency or a production client migration.
pub(super) async fn execute(
    command: &str,
    args: &[String],
    context: AttachedMetadataContext<'_>,
) -> Result<(Value, String)> {
    ensure!(
        context.peer.0,
        "Authenticated local metadata access is unavailable"
    );
    ensure!(
        context.subscribed,
        "Subscribe before accessing session metadata"
    );
    let invocation = match (command, args) {
        ("session_metadata_inspect", []) => None,
        ("session_metadata_invoke", [encoded]) => Some(
            serde_json::from_str::<CommandInvocation>(encoded)
                .map_err(|_| anyhow::anyhow!("Invalid structured metadata invocation"))?,
        ),
        _ => {
            bail!("Expected metadata inspect with no arguments or invoke with one JSON invocation")
        }
    };

    // Match the transition lock order: connections, then canonical sessions,
    // then a non-waiting Agent lock. No lock is released before commit returns.
    let connections = context.connections.read().await;
    let connection = connections
        .get(context.connection_id)
        .ok_or_else(|| anyhow::anyhow!("Session connection is no longer attached"))?;
    ensure!(
        connection.client_id == context.connection_id
            && connection.session_id == context.session_id,
        "Session attachment changed; inspect again"
    );
    let sessions = context.sessions.read().await;
    ensure!(
        sessions
            .get(context.session_id)
            .is_some_and(|owner| Arc::ptr_eq(owner, context.agent)),
        "Session runtime changed; inspect again"
    );
    let mut agent = context
        .agent
        .try_lock()
        .map_err(|_| anyhow::anyhow!("Session is busy; inspect again after the current turn"))?;
    ensure!(
        agent.session_id() == context.session_id,
        "Session runtime identity changed"
    );

    // The existing private daemon transport authorizes an attached connection
    // to edit its session's metadata. No caller-supplied capability is trusted.
    let capabilities = [METADATA_CAPABILITY.to_owned()];
    let trusted = MetadataAuthorityContext {
        owning_authority: &AUTHORITY,
        caller_identity: context.connection_id,
        capabilities: &capabilities,
        request_scope: context.connection_id,
    };
    let data = if let Some(invocation) = invocation {
        let outcome = agent.execute_metadata_command(&invocation, &trusted);
        if matches!(outcome, CommandOutcome::Completed { .. }) {
            crate::session_list_cache::invalidate();
        }
        serde_json::to_value(outcome)?
    } else {
        json!({
            "binding": {
                "target": CommandTarget::Session {
                    authority: AUTHORITY.clone(),
                    session: SessionId(agent.session_id().to_owned()),
                },
                "caller_identity": context.connection_id,
                "request_scope": context.connection_id,
                "capabilities": capabilities,
                "revision": agent.metadata_command_revision(),
            },
            "descriptors": metadata_descriptors(),
        })
    };
    Ok((data, "command.session_metadata.result".to_owned()))
}
