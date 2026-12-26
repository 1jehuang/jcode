//! Passive observation must not set delivery_lost, consume an inbox or
//! handoff, or obtain workspace authority. Only IDs and display data leave.
use super::*;
use crate::gateway::{
    GatewayMetrics, LiveTurnEvent, MAX_BODY_BYTES, TcpStream,
    cancellation::TurnCancellations,
    mobile, respond,
    turns::{self, StoredTurn},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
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
    provider: &str,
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
    let active = metrics
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cancellations
        .clone();
    let ctx = ctx.clone();
    let id = id.to_owned();
    let body =
        match tokio::task::spawn_blocking(move || snapshot(&ctx, &id, &active, viewer)).await? {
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
) -> Result<Option<Vec<u8>>> {
    let Some(mut cp) = checkpoint(ctx, id)? else {
        return Ok(None);
    };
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
    let mut text = String::new();
    let mut seq = 0;
    if let Some(token) = running.filter(|token| uuid(token)) {
        reply["state"] = "active".into();
        reply["active_turn_id"] = token.into();
        if viewer.mobile
            && let Some(ms) = cp.started_at_ms(token)
        {
            reply["active_turn_started_at_ms"] = ms.into();
        }
        if viewer.mobile
            && let Some(handle) = active.live_progress(tenant, id, token)
        {
            let p = handle.snapshot();
            seq = p.seq;
            if let Some(rows) = &p.execution_environments {
                reply["execution_environments"] = json!(rows);
            }
            // Do not export raw provider frames, tool arguments or reasoning.
            for event in &p.events {
                match event {
                    LiveTurnEvent::Text { text: delta } => text.push_str(delta),
                    LiveTurnEvent::RetryRollback { .. } => text.clear(),
                    _ => (),
                }
            }
            if p.events.is_empty() {
                text.clone_from(&p.text);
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
        let hash = Sha256::digest(serde_json::to_vec(&(
            tenant, id, revision, running, seq, &text,
        ))?);
        let cursor = hex::encode(hash);
        if viewer.known.as_ref() != Some(&cursor) {
            if running.is_some() {
                append_active(&mut saved, &mut cp, text);
            }
            reply["history"] =
                serde_json::to_value(mobile::history::event(id.to_owned(), saved, 4096))?;
        }
        reply["cursor"] = cursor.into();
    }
    Ok(Some(serde_json::to_vec(&reply)?))
}

fn append_active(saved: &mut StoredTranscript, cp: &mut TurnCheckpoint, text: String) {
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
        if !text.is_empty() {
            c.history
                .push(json!({"role":"assistant", "content":[{"type":"text","text":text}]}));
        }
        saved.context = context;
    }
    saved.turns.push(StoredTurn {
        prompt: std::mem::take(&mut cp.prompt),
        response: text,
    });
}
