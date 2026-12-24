//! Mobile input for an already running native turn. A continuity view may
//! see the lease of a draining generation, whose inbox and receipt events
//! are not in this process. Never start a turn, claim /result, reconnect a
//! worker or retry a POST here. Only the original executor can accept input.
use super::{Viewer, checkpoint, native_id, observe, pending_turn, revision};
use crate::TenantContext;
use crate::gateway::{GatewayMetrics, InterleaveRequest, LiveTurnEvent, TcpStream, respond, turns};
use anyhow::Result;
use serde::Deserialize;
use serde_json::json;
use std::sync::{Arc, Mutex};

#[cfg(target_os = "linux")]
mod peer;
#[cfg(target_os = "linux")]
pub(in crate::gateway) use peer::Peers;

pub(in crate::gateway) struct Request<'a> {
    session: &'a str,
    turn: &'a str,
    input: Option<&'a [u8]>,
    local_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Message {
    content: String,
    display_role: String,
    client_id: String,
}

fn valid_id(id: &str) -> bool {
    id.len() == 36 && uuid::Uuid::parse_str(id).is_ok_and(|id| !id.is_nil())
}

fn message(raw: &[u8], turn: &str) -> Option<InterleaveRequest> {
    let Ok(input) = serde_json::from_slice::<Message>(raw) else {
        return None;
    };
    (input.display_role == "user"
        && valid_id(&input.client_id)
        && !input.client_id.eq_ignore_ascii_case(turn)
        && !input.content.trim().is_empty()
        && input.content.len() <= 200_000
        && jcode_provider_metadata::chat_key_warning(&input.content).is_none())
    .then_some(InterleaveRequest {
        content: input.content,
        display_role: Some(input.display_role),
        images: Vec::new(),
        client_id: Some(input.client_id),
    })
}

// The phone only needs the sequence and proof of injection, not somebody's
// reasoning, prompts, tool arguments, worker state or the unconsumed inbox.
fn receipts<'a>(seq: u64, injected: impl Iterator<Item = &'a Vec<String>>) -> Reply {
    let events: Vec<_> = injected
        .filter_map(|ids| {
            let client_ids: Vec<_> = ids.iter().filter(|id| valid_id(id)).collect();
            (!client_ids.is_empty()).then(|| {
                json!({
                    "kind":"interleaved", "display_role":"user", "client_ids":client_ids,
                })
            })
        })
        .collect();
    Reply::Progress(json!({"seq":seq, "events":events}).to_string())
}

enum Reply {
    Progress(String),
    Queued,
    Rejected,
    Missing,
    Unavailable,
}

impl<'a> Request<'a> {
    pub(in crate::gateway) fn parse(
        session: &'a str,
        tail: &'a str,
        method: &str,
        body: &'a [u8],
        viewer: &Viewer,
    ) -> Option<Self> {
        if !viewer.mobile || viewer.known.is_some() || viewer.revision.is_some() {
            return None;
        }
        let (turn, operation) = tail.split_once('/')?;
        let input = match (method, operation) {
            ("GET", "progress") if body.is_empty() => None,
            ("POST", "interleave") => Some(body),
            _ => return None,
        };
        Some(Self {
            session,
            turn,
            input,
            local_only: viewer.local_only,
        })
    }

    pub(in crate::gateway) async fn handle(
        self,
        stream: &mut TcpStream,
        ctx: &TenantContext,
        provider: &str,
        grant: &str,
        metrics: &Mutex<GatewayMetrics>,
    ) -> Result<()> {
        let (status, body) = match self.route(ctx, provider, grant, metrics).await {
            Reply::Progress(body) => {
                return observe::respond_private(stream, body.as_bytes()).await;
            }
            Reply::Queued => {
                return respond(
                    stream,
                    "202 Accepted",
                    "application/json",
                    br#"{"queued":true}"#,
                )
                .await;
            }
            Reply::Rejected => ("400 Bad Request", "invalid phone message"),
            Reply::Missing if self.input.is_some() => ("409 Conflict", "turn unavailable"),
            Reply::Missing => ("404 Not Found", "no active turn"),
            // Ambiguous after a write. Never turn transport loss into a
            // definitive refusal or send the same message to a second owner.
            Reply::Unavailable => ("503 Service Unavailable", "could not confirm delivery"),
        };
        respond(stream, status, "text/plain", body.as_bytes()).await
    }

    async fn route(
        &self,
        ctx: &TenantContext,
        provider: &str,
        _grant: &str,
        metrics: &Mutex<GatewayMetrics>,
    ) -> Reply {
        let (session, turn) = (self.session, self.turn);
        if !native_id(session)
            || !valid_id(turn)
            || !matches!(provider, "openai" | "anthropic")
            || ctx.tenant_id().is_local()
        {
            return Reply::Missing;
        }
        let input = match self.input {
            Some(raw) => match message(raw, turn) {
                Some(input) => Some(input),
                None => return Reply::Rejected,
            },
            None => None,
        };
        let registry = metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancellations
            .clone();
        let tenant = ctx.tenant_id().as_key();
        let local = registry.live_progress(tenant, session, turn);
        // Mobile uses an account-scoped Anthropic grant for *viewing* any
        // native provider. Only a write needs the original provider slot.
        let writing = input.is_some();
        let check = (
            ctx.clone(),
            session.to_owned(),
            turn.to_owned(),
            provider.to_owned(),
        );
        // Registration can briefly precede admission, and can outlive a
        // handoff. Don't use a previous committed reply as a running turn.
        if !matches!(
            tokio::task::spawn_blocking(move || {
                let (ctx, sid, tid, provider) = check;
                let Some(cp) = checkpoint(&ctx, &sid)? else {
                    return Ok::<_, anyhow::Error>(false);
                };
                Ok(cp.in_flight
                    && matches!(cp.provider.as_str(), "openai" | "anthropic")
                    && (!writing || cp.provider == provider)
                    && pending_turn(&cp) == Some(&tid)
                    && ctx
                        .store()
                        .read_optional(format!("handoffs/{sid}.json"))?
                        .is_none()
                    && revision(&turns::load_transcript(&ctx, &sid)?)? != Some(&tid))
            })
            .await,
            Ok(Ok(true))
        ) {
            return Reply::Missing;
        }
        if let Some(progress) = local {
            if !registry
                .live_progress(tenant, session, turn)
                .is_some_and(|p| Arc::ptr_eq(&p, &progress))
            {
                return Reply::Missing;
            }
            return if let Some(input) = input {
                if registry.enqueue(tenant, session, turn, input, Some(&progress)) {
                    Reply::Queued
                } else {
                    Reply::Missing
                }
            } else {
                let p = progress.snapshot();
                receipts(
                    p.seq,
                    p.events.iter().filter_map(|event| match event {
                        LiveTurnEvent::Interleaved {
                            display_role: Some(role),
                            client_ids,
                            ..
                        } if role == "user" => Some(client_ids),
                        _ => None,
                    }),
                )
            };
        }
        if self.local_only {
            return Reply::Missing;
        }
        #[cfg(target_os = "linux")]
        {
            let peers = metrics
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .phone_peers
                .clone();
            peers.send(ctx, session, turn, _grant, input).await
        }
        #[cfg(not(target_os = "linux"))]
        Reply::Missing
    }
}
