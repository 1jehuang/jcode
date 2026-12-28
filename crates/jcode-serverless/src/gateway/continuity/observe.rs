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
    pub(in crate::gateway) tool_intents: bool,
    pub(in crate::gateway) tool_metrics: bool,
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
            // Older gateways reject unknown continuity-* headers. They can
            // safely ignore this display-only opt-in and return bare cards.
            "x-jcode-phone-tool-intents" if !self.tool_intents && value == "1" => {
                self.tool_intents = true
            }
            "x-jcode-phone-tool-metrics" if !self.tool_metrics && value == "1" => {
                self.tool_metrics = true
            }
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

// A dead executor cannot publish its final seal. Only a current-format,
// non-queued attempt can be identified for review. This is NOT proof that a
// tool did (or did not) run. In particular, never turn it into `failed`.
fn review_candidate(cp: &TurnCheckpoint) -> Option<&str> {
    let turn = match (&cp.pending_turn_id, &cp.continuity) {
        (Some(turn), None) => turn,
        (None, Some(seal)) if seal.outcome == Outcome::Executing => &seal.turn_id,
        _ => return None,
    };
    (cp.in_flight
        && matches!(cp.provider.as_str(), "anthropic" | "openai")
        && cp.pending_dispatch.is_none()
        && cp.grant_provider.is_none()
        && uuid(turn)
        && cp.recent_attempt_ids.last() == Some(turn))
    .then_some(turn)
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
    let local = active.active_turn_id(tenant, id);
    let pending = pending_turn(&cp);
    let leased = local.is_none() && cp.in_flight && pending.is_some() && other_owner(ctx, id)?;
    // The executor may have finished between the initial checkpoint and
    // observing the unlocked lease. Recheck *after* the owner is gone, then
    // read the transcript and handoff. A queued dispatch or a continuation
    // may still start and must never be acknowledged as a lost receipt.
    let review = if !viewer.mobile
        && local.is_none()
        && !leased
        && let Some(turn) = review_candidate(&cp)
    {
        // Pin the recheck and handoff test together. A consumer of an
        // existing handoff could otherwise start between those two reads.
        let lock = ctx.store().scoped_reader(format!("handoffs/{id}.lock"))?;
        lock.try_lock_shared()?;
        let current = checkpoint(ctx, id)?;
        ensure!(
            current.as_ref().is_some_and(
                |now| now.provider == cp.provider && review_candidate(now) == Some(turn)
            ),
            "turn transitioning"
        );
        let handoff = ctx.store().read_optional(format!("handoffs/{id}.json"))?;
        lock.unlock()?;
        handoff.is_none().then_some(turn)
    } else {
        None
    };
    let mut saved = turns::load_transcript(ctx, id)?;
    let revision = revision(&saved)?;
    let mut reply = json!({"tenant_id":tenant,"session_id":id});
    if let Some(rev) = revision {
        reply["revision"] = rev.into()
    }
    if matches!(cp.provider.as_str(), "anthropic" | "openai") {
        reply["provider"] = cp.provider.as_str().into();
    }
    // Registration can briefly precede checkpoint publication or outlive the
    // commit. Never show the previous attempt as the newly registered turn.
    let running = if let Some(token) = &local {
        ensure!(
            Some(token.as_str()) == pending && Some(token.as_str()) != revision,
            "turn transitioning"
        );
        Some(token.as_str())
    } else if leased {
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
                live = live_rows(p, &viewer);
            }
        }
    } else if ctx
        .store()
        .read_optional(format!("handoffs/{id}.json"))?
        .is_some()
    {
        reply["state"] = "blocked".into();
        reply["reason"] = "handoff".into();
    } else if let Some(turn) = review
        && saved.last_turn_id.as_deref() != Some(turn)
        && !saved.native_commits.iter().any(|c| c.turn_id == turn)
    {
        // The desktop still requires a second authenticated read and the
        // exact local warning code before it will accept a new message.
        reply["state"] = "blocked".into();
        reply["reason"] = "unknown_outcome".into();
        reply["failed_turn_id"] = turn.into();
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
        // Saved failures use a different role for receipt-aware phones even
        // without a live tail. Never let an old cursor hide that transition.
        let mut hash = Sha256::new();
        // Older projections omitted native search rows (and earlier ones
        // omitted compacted prompts) without changing the stored revision.
        hash.update(b"mobile-history-v2:");
        if viewer.tool_metrics {
            hash.update(b"tool-metrics-v1:");
        }
        hash.update(serde_json::to_vec(&(tenant, id, revision, running, &live))?);
        let cursor = hex::encode(hash.finalize());
        if viewer.known.as_ref() != Some(&cursor) {
            if running.is_some() {
                append_active_prompt(&mut saved, &mut cp);
            }
            reply["history"] = serde_json::to_value(mobile::history::event_with_live(
                id.to_owned(),
                saved,
                4096,
                live,
                viewer.tool_metrics,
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

// Only pending calls need a scratch buffer. Never parse a suffix after
// overflow, or retry a malformed object as a partial JSON substring.
const MAX_INTENT_INPUT: usize = 1024 * 1024;

fn attach_intent(row: &mut HistoryMessage, input: &str) {
    use jcode_message_types::provider_native::{
        PROVIDER_NATIVE_WEB_SEARCH_TOOL, is_provider_native_tool_id,
    };

    // Deserialize only allowlisted fields. Struct deserialization also
    // accepts sequences, so require an object explicitly. Nested fields,
    // duplicate intents and incomplete JSON never become display strings.
    #[derive(serde::Deserialize)]
    struct DisplayInput {
        intent: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct SearchInput {
        query: String,
    }
    let Some(tool) = &mut row.tool else { return };
    if !input.trim_start().starts_with('{') {
        return;
    }
    let Ok(display) = serde_json::from_str::<DisplayInput>(input) else {
        return;
    };
    let intent = display
        .intent
        .as_deref()
        .and_then(mobile::history::display_intent)
        .or_else(|| {
            // Hosted search has no caller-defined schema. The provider adapter
            // already folds multiple searches and page actions into one query.
            if tool.name != PROVIDER_NATIVE_WEB_SEARCH_TOOL || !is_provider_native_tool_id(&tool.id)
            {
                return None;
            }
            let search = serde_json::from_str::<SearchInput>(input).ok()?;
            mobile::history::search_subject(&search.query)
        });
    if let Some(intent) = intent {
        tool.input = json!({"intent":intent});
    }
}

/// Fold the ordered display stream, not the provider's accumulated text.
/// A tool occupies its first position even if parallel calls finish in reverse
/// order. Never copy raw arguments, output, reasoning or private interleaves.
fn live_rows(progress: &LiveTurnProgress, viewer: &Viewer) -> Vec<HistoryMessage> {
    use LiveTurnEvent as E;
    let intents = viewer.tool_intents;
    let mut rows: Vec<HistoryMessage> = Vec::new();
    // Bind a call's first position to its last result event. Compute display
    // metrics only after folding retries, duplicate events and late names.
    let mut calls = HashMap::<&String, (usize, Option<usize>)>::new();
    let mut inputs = HashMap::<usize, String>::new();
    let mut dispatched = 0;
    for (event_index, event) in progress.events.iter().enumerate() {
        match event {
            E::Text { text } if !text.is_empty() => {
                if let Some(last) = rows.last_mut().filter(|m| m.role == "assistant") {
                    last.content.push_str(text);
                } else {
                    rows.push(assistant(text));
                }
            }
            E::ToolInput {
                id: Some(id),
                delta,
            } if intents => {
                // The agent resolves legacy provider deltas to their call ID.
                // Do not guess an owner when the stream has no such binding.
                if let Some((index, _)) = calls.get(id)
                    && let Some(input) = inputs.get_mut(index)
                {
                    if delta.len() <= MAX_INTENT_INPUT - input.len() {
                        input.push_str(delta);
                    } else {
                        inputs.remove(index);
                    }
                }
            }
            E::ToolStart { id, .. } | E::ToolExec { id } | E::ToolDone { id, .. }
                if !id.is_empty() =>
            {
                let (index, done) = calls.entry(id).or_insert_with(|| {
                    let index = rows.len();
                    if intents && matches!(event, E::ToolStart { .. }) {
                        inputs.insert(index, String::new());
                    }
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
                    (index, None)
                });
                let row = &mut rows[*index];
                if let E::ToolStart { name, .. } = event {
                    if let Some(tool) = &mut row.tool
                        && !name.is_empty()
                    {
                        tool.name.clone_from(name);
                    }
                } else {
                    dispatched = dispatched.max(*index + 1);
                    if let Some(input) = inputs.remove(index) {
                        attach_intent(row, &input);
                    }
                    if let E::ToolDone { is_error, .. } = event {
                        *done = Some(event_index);
                        // Keep the legacy success shape for older clients. An
                        // intent is not proof of an empty tool result.
                        row.role = if *is_error {
                            "tool_failed"
                        } else if viewer.tool_metrics
                            || row.tool.as_ref().is_some_and(|t| !t.input.is_null())
                        {
                            "tool_succeeded"
                        } else {
                            "tool"
                        }
                        .into();
                    } else if row.role == "tool_start" {
                        row.role = "tool_running".into();
                    }
                }
            }
            E::RetryRollback { .. } => {
                // Discard this attempt's partial text and input, not earlier
                // tool rounds or a call already dispatched to a worker.
                rows.truncate(dispatched);
                calls.retain(|_, (index, _)| *index < dispatched);
                inputs.clear();
            }
            _ => {}
        }
    }
    for (index, input) in inputs {
        attach_intent(&mut rows[index], &input);
    }
    if viewer.tool_metrics {
        for (index, event) in calls.into_values() {
            if let Some(event) = event
                && let Some(tool) = &mut rows[index].tool
                && let Some((bytes, changes)) = progress.tool_receipt(event, &tool.name)
            {
                tool.input["output_bytes"] = bytes.into();
                if let Some(lines) = changes {
                    tool.input["changes"] = json!(lines);
                }
            }
        }
    }
    if progress.events.is_empty() && !progress.text.is_empty() {
        rows.push(assistant(&progress.text));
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

#[cfg(test)]
fn preview(events: &[LiveTurnEvent], legacy: &str, intents: bool) -> Vec<HistoryMessage> {
    live_rows(
        &LiveTurnProgress {
            events: events.to_vec(),
            text: legacy.into(),
            ..Default::default()
        },
        &Viewer {
            tool_intents: intents,
            ..Default::default()
        },
    )
}

#[test]
fn only_a_complete_explicit_intent_can_leave_the_live_call() {
    use LiveTurnEvent::*;
    let project = |deltas: &[&str]| {
        let mut events = vec![ToolStart {
            id: "a".into(),
            name: "bash".into(),
        }];
        events.extend(deltas.iter().map(|s| ToolInput {
            id: Some("a".into()),
            delta: (*s).into(),
        }));
        preview(&events, "", true)
            .pop()
            .unwrap()
            .tool
            .unwrap()
            .input
    };
    for invalid in [
        r#"{"command":"private","nested":{"intent":"private"}}"#,
        r#"{"intent":"private","intent":"duplicate"}"#,
        r#"{"intent":"unfinished""#,
        r#"{"intent":"one"} {"intent":"two"}"#,
        r#"{"intent":{"intent":"private"}}"#,
        r#"["private"]"#,
        r#"{"intent":" \n\u202e\t"}"#,
    ] {
        assert_eq!(project(&[invalid]), Value::Null);
    }
    assert_eq!(
        project(&[&" ".repeat(MAX_INTENT_INPUT + 1), r#"{"intent":"suffix"}"#]),
        Value::Null
    );
    assert_eq!(
        project(&[
            r#"{"intent":"  Check\n\u202e  \u6d77 sk-testabcdefghijk"#,
            r#"lmno", "command":"private"}"#
        ]),
        json!({"intent":"Check 海 sk-[redacted]"})
    );
    let long = json!({"intent":"🗺".repeat(201)}).to_string();
    assert_eq!(
        project(&[&long]),
        json!({"intent":format!("{}…", "🗺".repeat(200))})
    );
}

#[test]
fn native_web_search_previews_only_the_stated_intent_or_normalized_query() {
    use LiveTurnEvent::*;
    let show = |id: &str, name: &str, input: &str| {
        let events = [
            ToolStart {
                id: id.into(),
                name: name.into(),
            },
            ToolInput {
                id: Some(id.into()),
                delta: input.into(),
            },
            ToolExec { id: id.into() },
        ];
        let rows = preview(&events, "", true);
        assert_eq!(rows[0].role, "tool_running");
        assert!(
            preview(&events, "", false)[0]
                .tool
                .as_ref()
                .unwrap()
                .input
                .is_null()
        );
        rows[0].tool.as_ref().unwrap().input.clone()
    };
    let input = r#"{"query":"  ferry\n times \u202e sk-testabcdefghijklmno", "sources":[{"title":"private"}]}"#;
    assert_eq!(
        show("ws_1", "web_search", input),
        json!({"intent":"ferry times sk-[redacted]"})
    );
    assert_eq!(
        show(
            "srvtoolu_1",
            "web_search",
            r#"{"intent":"Check departures","query":"private"}"#
        ),
        json!({"intent":"Check departures"})
    );
    assert_eq!(
        show(
            "srvtoolu_2",
            "web_search",
            r#"{"intent":"  ","query":"harbor tide"}"#
        ),
        json!({"intent":"harbor tide"})
    );
    assert_eq!(
        show(
            "ws_2",
            "web_search",
            r#"{"query":"https://example.org/ferry?key=private#detail"}"#
        ),
        json!({"intent":"https://example.org/ferry"})
    );
    assert_eq!(show("ws_1", "session_search", input), Value::Null);
    assert_eq!(show("call_1", "web_search", input), Value::Null);
    for invalid in [
        r#"{"query":""}"#,
        r#"{"query":"private""#,
        r#"{"query":"duplicate","query":"private"}"#,
        r#"{"query":"private"}{"query":"other"}"#,
        r#"{"nested":{"query":"private"}}"#,
        r#"{"intent":"one","intent":"two","query":"private"}"#,
        r#"[null,"private"]"#,
    ] {
        assert_eq!(
            show("ws_1", "web_search", invalid),
            Value::Null,
            "{invalid}"
        );
    }
}

#[test]
fn missing_or_reused_call_ids_cannot_inherit_another_intent() {
    use LiveTurnEvent::*;
    let start = || ToolStart {
        id: "a".into(),
        name: "read".into(),
    };
    let input = |id: Option<&str>| ToolInput {
        id: id.map(str::to_owned),
        delta: r#"{"intent":"not for this call"}"#.into(),
    };
    let events = [
        start(),
        input(Some("a")),
        RetryRollback { attempt: 1, max: 2 },
        input(Some("a")),
        start(),
        input(None),
        input(Some("b")),
        ToolExec { id: "a".into() },
        input(Some("a")),
        ToolDone {
            id: "a".into(),
            output: "not for display".into(),
            is_error: false,
        },
    ];
    let rows = preview(&events, "", true);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].role, "tool");
    assert!(rows[0].tool.as_ref().unwrap().input.is_null());
    assert_eq!(rows, preview(&events, "", false));
}

#[test]
fn completed_metrics_are_per_result_and_cannot_come_from_arguments() {
    use LiveTurnEvent::*;
    let output = "Edited f: replaced 1 occurrence(s)\n1- old\n1+ private\n2+ 界";
    let mut progress = LiveTurnProgress::default();
    for id in ["edit", "bad", "empty", "still-running"] {
        progress.events.push(ToolStart {
            id: id.into(),
            name: "edit".into(),
        });
        progress.events.push(ToolInput {
            id: Some(id.into()),
            delta:
                r#"{"intent":"Update docs","output_bytes":800000,"changes":[9,9],"path":"private"}"#
                    .into(),
        });
        progress.events.push(ToolExec { id: id.into() });
    }
    for (id, text, is_error) in [
        ("empty", "", false),
        ("bad", output, true),
        ("edit", output, false),
    ] {
        progress.events.push(ToolDone {
            id: id.into(),
            output: text.into(),
            is_error,
        });
    }
    let rows = live_rows(
        &progress,
        &Viewer {
            tool_intents: true,
            tool_metrics: true,
            ..Default::default()
        },
    );
    let inputs: Vec<_> = rows
        .iter()
        .map(|r| r.tool.as_ref().unwrap().input.clone())
        .collect();
    assert_eq!(
        inputs,
        [
            json!({"intent":"Update docs","output_bytes":output.len(),"changes":[2,1]}),
            json!({"intent":"Update docs","output_bytes":output.len()}),
            json!({"intent":"Update docs","output_bytes":0}),
            json!({"intent":"Update docs"}),
        ]
    );
    assert!(rows.iter().all(|r| r.content.is_empty()));
    assert!(!serde_json::to_string(&rows).unwrap().contains("private"));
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
    let rows = preview(&events, "stale legacy text", false);
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0], assistant("First."));
    assert_eq!(rows[1].role, "tool");
    assert_eq!(rows[2], assistant("Second."));
    assert_eq!(rows[3].role, "tool_running");
    assert_eq!(rows[3].tool.as_ref().unwrap().name, "read");
    assert_eq!(preview(&[], "legacy", true), [assistant("legacy")]);
}
