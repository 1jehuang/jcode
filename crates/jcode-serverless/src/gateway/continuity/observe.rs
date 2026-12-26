//! Passive observation must not set delivery_lost, consume an inbox or
//! handoff, or obtain workspace authority. Only IDs and display data leave.
use super::*;
use crate::gateway::{
    GatewayMetrics, LiveTurnEvent, LiveTurnProgress, MAX_BODY_BYTES, TcpStream,
    cancellation::TurnCancellations,
    mobile, respond,
    turns::{self, StoredTurn},
};
use jcode_harness_api::{HistoryMessage, HistoryTool};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;
use tokio::io::AsyncWriteExt;

#[derive(Default)]
pub(in crate::gateway) struct Viewer {
    pub(in crate::gateway) mobile: bool,
    pub(super) known: Option<String>,
    pub(in crate::gateway) local_only: bool,
    pub(in crate::gateway) revision: Option<String>,
}

impl Viewer {
    pub(in crate::gateway) fn record(&mut self, name: &str, value: &str) -> bool {
        match name {
            // A peer can only narrow routing, never authorize an operation.
            // Pre-upgrade owners ignore this non-continuity header.
            "x-jcode-phone-local" if !self.local_only && value == "1" => self.local_only = true,
            "x-jcode-continuity-view" if !self.mobile && value == "mobile" => self.mobile = true,
            "x-jcode-continuity-known"
                if self.known.is_none()
                    && value.len() == 64
                    && value.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                self.known = Some(value.into())
            }
            "x-jcode-continuity-revision" if self.revision.is_none() && uuid(value) => {
                self.revision = Some(value.into())
            }
            _ => return false,
        }
        true
    }
}

pub(in crate::gateway) async fn observe(
    stream: &mut TcpStream,
    ctx: &TenantContext,
    (provider, grant): (&str, &str),
    method: &str,
    id: &str,
    viewer: Viewer,
    metrics: &Mutex<GatewayMetrics>,
) -> Result<()> {
    if method != "GET" {
        return respond(
            stream,
            "405 Method Not Allowed",
            "text/plain",
            b"GET required",
        )
        .await;
    }
    if !native_id(id) || viewer.revision.is_some() || (!viewer.mobile && viewer.known.is_some()) {
        return respond(
            stream,
            "400 Bad Request",
            "text/plain",
            b"invalid native session request",
        )
        .await;
    }
    if ctx.tenant_id().is_local() || !matches!(provider, "openai" | "anthropic") {
        return respond(
            stream,
            "403 Forbidden",
            "text/plain",
            b"hosted grant required",
        )
        .await;
    }
    let body = match read(ctx, id, viewer, metrics, grant).await {
        Ok(Some(bytes)) if bytes.len() <= MAX_BODY_BYTES => bytes,
        Ok(None) => {
            return respond(stream, "404 Not Found", "text/plain", b"no native session").await;
        }
        _ => {
            return respond(
                stream,
                "409 Conflict",
                "text/plain",
                b"session state unavailable",
            )
            .await;
        }
    };
    respond_private(stream, &body).await
}

async fn read(
    ctx: &TenantContext,
    id: &str,
    viewer: Viewer,
    metrics: &Mutex<GatewayMetrics>,
    _grant: &str,
) -> Result<Option<Vec<u8>>> {
    let ctx = ctx.clone();
    let id = id.to_owned();
    let (ctx, id, cp) = tokio::task::spawn_blocking(move || {
        let cp = checkpoint(&ctx, &id);
        (ctx, id, cp)
    })
    .await?;
    let Some(cp) = cp? else { return Ok(None) };
    let active = metrics
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cancellations
        .clone();
    // Fresh connections can land on the new generation while the tool and
    // its entire event timeline still belong to the previous process.
    #[cfg(target_os = "linux")]
    let peer = if viewer.mobile
        && !viewer.local_only
        && cp.in_flight
        && let Some(turn) = pending_turn(&cp).filter(|t| uuid(t))
        && active
            .active_turn_id(ctx.tenant_id().as_key(), &id)
            .is_none()
    {
        let peers = metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .phone_peers
            .clone();
        peers.display(&ctx, &id, turn, _grant).await?
    } else {
        None
    };
    #[cfg(not(target_os = "linux"))]
    let peer = None;
    tokio::task::spawn_blocking(move || snapshot(&ctx, &id, &active, viewer, cp, peer))
        .await?
        .map(Some)
}

pub(super) async fn respond_private(stream: &mut TcpStream, body: &[u8]) -> Result<()> {
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body).await?;
    Ok(())
}

// A draining gateway has its own progress registry. A durable in-flight
// record alone does NOT mean the executor survived. Do not create a lock
// file, write to it or hold it while reading history.
pub(super) fn other_owner(ctx: &TenantContext, id: &str) -> Result<bool> {
    let file = ctx.store().scoped_reader(format!("handoffs/{id}.lock"))?;
    match file.try_lock_shared() {
        Ok(()) => {
            file.unlock()?;
            Ok(false)
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

fn snapshot(
    ctx: &TenantContext,
    id: &str,
    active: &TurnCancellations,
    viewer: Viewer,
    mut cp: TurnCheckpoint,
    peer: Option<LiveTurnProgress>,
) -> Result<Vec<u8>> {
    let tenant = ctx.tenant_id().as_key();
    let mut saved = turns::load_transcript(ctx, id)?;
    let revision = revision(&saved)?;
    let mut reply = json!({"tenant_id":tenant,"session_id":id});
    if let Some(rev) = revision {
        reply["revision"] = rev.into()
    }
    if matches!(cp.provider.as_str(), "anthropic" | "openai") {
        reply["provider"] = cp.provider.as_str().into();
    }
    let local = active.active_turn_id(tenant, id);
    let pending = pending_turn(&cp);
    // Registration can briefly precede checkpoint publication or outlive the
    // commit. Never show the previous attempt as the newly registered turn.
    let running = if let Some(token) = &local {
        ensure!(
            Some(token.as_str()) == pending && Some(token.as_str()) != revision,
            "turn transitioning"
        );
        Some(token.as_str())
    } else if cp.in_flight && pending.is_some() && other_owner(ctx, id)? {
        ensure!(pending != revision, "turn transitioning");
        pending
    } else {
        None
    };
    let mut live = Vec::new();
    if let Some(token) = running.filter(|token| uuid(token)) {
        reply["state"] = "active".into();
        reply["active_turn_id"] = token.into();
        if viewer.mobile
            && let Some(ms) = cp.started_at_ms(token)
        {
            reply["active_turn_started_at_ms"] = ms.into();
        }
        if viewer.mobile {
            let handle = active.live_progress(tenant, id, token);
            let progress = handle.as_ref().map(|handle| handle.snapshot());
            if let Some(p) = progress.as_deref().or(peer.as_ref()) {
                if let Some(rows) = &p.execution_environments {
                    reply["execution_environments"] = json!(rows);
                }
                live = live_rows(&p.events, &p.text);
            }
        }
    } else if ctx
        .store()
        .read_optional(format!("handoffs/{id}.json"))?
        .is_some()
    {
        reply["state"] = "blocked".into();
        reply["reason"] = "handoff".into();
    } else if let Some(reason) = blocked(&cp, &saved, revision) {
        reply["state"] = "blocked".into();
        reply["reason"] = reason.into();
        if let Some(seal) = &cp.continuity
            && matches!(seal.outcome, Outcome::Failed | Outcome::UnknownOutcome)
        {
            reply["failed_turn_id"] = seal.turn_id.as_str().into();
        }
    } else {
        reply["state"] = "ready".into();
    }
    if !viewer.mobile {
        // No preview matching: a desktop can restore a suffix only if it has
        // a durable identity in this exact chain. Never send partial pairs.
        let start = saved.turns.len() - saved.native_commits.len();
        reply["committed"] = Value::Array(saved.native_commits.iter().zip(&saved.turns[start..]).map(|(c,turn)|
            json!({"turn_id":c.turn_id,"mobile":c.mobile,"prompt":turn.prompt,"response":turn.response})).collect());
    } else if reply["state"] != "blocked" {
        // A status-only change must refresh the cards. Private reasoning and
        // argument deltas need not make a phone download the entire chat.
        let hash = Sha256::digest(serde_json::to_vec(&(tenant, id, revision, running, &live))?);
        let cursor = hex::encode(hash);
        if viewer.known.as_ref() != Some(&cursor) {
            if running.is_some() {
                append_active_prompt(&mut saved, &mut cp);
            }
            reply["history"] = serde_json::to_value(mobile::history::event_with_live(
                id.to_owned(),
                saved,
                4096,
                live,
            ))?;
        }
        reply["cursor"] = cursor.into();
    }
    Ok(serde_json::to_vec(&reply)?)
}

fn append_active_prompt(saved: &mut StoredTranscript, cp: &mut TurnCheckpoint) {
    // Context can contain a newer local prefix on a first native turn. Do
    // not project the checkpoint itself, only the normal display history.
    let mut context = cp.context.take().or_else(|| saved.context.take());
    if let Some(c) = &mut context {
        let prompt = c.current_message.take().unwrap_or_else(|| {
            json!({
                "role":"user", "content":[{"type":"text","text":cp.prompt}]
            })
        });
        c.history.push(prompt);
        saved.context = context;
    } else if let Some(history) = saved.relay_history.as_mut().filter(|h| !h.is_empty()) {
        history.push(json!({"role":"user", "content":[{"type":"text","text":cp.prompt}]}));
    }
    saved.turns.push(StoredTurn {
        prompt: std::mem::take(&mut cp.prompt),
        response: String::new(),
    });
}

/// Fold the ordered display stream, not the provider's accumulated text.
/// A tool occupies its first position even if parallel calls finish in reverse
/// order. Never copy arguments, output, reasoning or interleaved private data.
fn live_rows(events: &[LiveTurnEvent], legacy: &str) -> Vec<HistoryMessage> {
    use LiveTurnEvent as E;
    let mut rows: Vec<HistoryMessage> = Vec::new();
    let mut calls = HashMap::new();
    let mut dispatched = 0;
    for event in events {
        match event {
            E::Text { text } if !text.is_empty() => {
                if let Some(last) = rows.last_mut().filter(|m| m.role == "assistant") {
                    last.content.push_str(text);
                } else {
                    rows.push(assistant(text));
                }
            }
            E::ToolStart { id, .. } | E::ToolExec { id } | E::ToolDone { id, .. }
                if !id.is_empty() =>
            {
                let index = *calls.entry(id).or_insert_with(|| {
                    let index = rows.len();
                    rows.push(HistoryMessage {
                        role: "tool_start".into(),
                        content: String::new(),
                        tool: Some(HistoryTool {
                            id: id.clone(),
                            name: "tool".into(),
                            input: Value::Null,
                        }),
                        response_stats: None,
                    });
                    index
                });
                let row = &mut rows[index];
                if let E::ToolStart { name, .. } = event {
                    if let Some(tool) = &mut row.tool
                        && !name.is_empty()
                    {
                        tool.name.clone_from(name);
                    }
                } else {
                    dispatched = dispatched.max(index + 1);
                    if let E::ToolDone { is_error, .. } = event {
                        // Older phones treat "tool" as a confirmed success.
                        row.role = if *is_error { "tool_failed" } else { "tool" }.into();
                    } else if row.role == "tool_start" {
                        row.role = "tool_running".into();
                    }
                }
            }
            E::RetryRollback { .. } => {
                // Discard this attempt's partial text and input, not earlier
                // tool rounds or a call already dispatched to a worker.
                rows.truncate(dispatched);
                calls.retain(|_, index| *index < dispatched);
            }
            _ => {}
        }
    }
    if events.is_empty() && !legacy.is_empty() {
        rows.push(assistant(legacy));
    }
    rows.retain(|row| row.tool.is_some() || !row.content.trim().is_empty());
    rows
}

fn assistant(text: &str) -> HistoryMessage {
    HistoryMessage {
        role: "assistant".into(),
        content: text.into(),
        tool: None,
        response_stats: None,
    }
}

#[test]
fn retry_keeps_dispatched_rounds_and_drops_only_uncommitted_progress() {
    use LiveTurnEvent::*;
    let start = |id: &str| ToolStart {
        id: id.into(),
        name: "read".into(),
    };
    let events = [
        Text {
            text: "First.".into(),
        },
        start("a"),
        ToolDone {
            id: "a".into(),
            output: "not display text".into(),
            is_error: false,
        },
        ToolExec { id: "a".into() },
        Text {
            text: "partial".into(),
        },
        start("b"),
        RetryRollback { attempt: 1, max: 2 },
        Text {
            text: "Second.".into(),
        },
        ToolExec { id: "b".into() },
        start("b"),
        start("b"),
    ];
    let rows = live_rows(&events, "stale legacy text");
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0], assistant("First."));
    assert_eq!(rows[1].role, "tool");
    assert_eq!(rows[2], assistant("Second."));
    assert_eq!(rows[3].role, "tool_running");
    assert_eq!(rows[3].tool.as_ref().unwrap().name, "read");
    assert_eq!(live_rows(&[], "legacy"), [assistant("legacy")]);
}
