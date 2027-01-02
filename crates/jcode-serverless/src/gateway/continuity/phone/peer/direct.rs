//! Direct Cloud turns stay on their original executor until completion. A new
//! gateway accepts new work, but it must not use its empty process-local inbox
//! or event buffer as evidence that a predecessor's turn has disappeared.
use super::*;
use crate::gateway::{
    GatewayMetrics, cancellation, mobile, respond, response_usage::ReceiptHeaders, turns,
    valid_mobile_id,
};
use std::sync::Mutex;

pub(in crate::gateway) struct Direct<'a> {
    session: &'a str,
    turn: &'a str,
    operation: Operation<'a>,
    receipts: &'a ReceiptHeaders,
}

enum Operation<'a> {
    Read(ReadMode),
    Interleave(&'a [u8]),
}

impl<'a> Direct<'a> {
    pub(in crate::gateway) fn parse(
        path: &'a str,
        method: &str,
        body: &'a [u8],
        receipts: &'a ReceiptHeaders,
    ) -> Option<Self> {
        let (session, rest) = path.split_once("/turns/")?;
        let (turn, action) = rest.split_once('/')?;
        if !valid_mobile_id(session) || !super::super::valid_id(turn) {
            return None;
        }
        let operation = match (method, action) {
            ("GET", "result") if body.is_empty() => Operation::Read(ReadMode::DirectResult {
                serving_model: receipts.serving_model,
            }),
            ("GET", "progress") if body.is_empty() => Operation::Read(ReadMode::DirectProgress {
                probe: receipts.probe(),
            }),
            ("POST", "interleave") => Operation::Interleave(body),
            _ => return None,
        };
        Some(Self {
            session,
            turn,
            operation,
            receipts,
        })
    }

    async fn pending(&self, ctx: &TenantContext) -> Result<bool> {
        let store = ctx.store().clone();
        let session = self.session.to_owned();
        let clock =
            tokio::task::spawn_blocking(move || mobile::remote_clock(&store, &session)).await??;
        Ok(clock.is_some_and(|(id, _)| id == self.turn))
    }

    /// False means use the ordinary local handler. Never fall through after
    /// offering an input to an owner, not even on a timeout or incomplete ack.
    pub(in crate::gateway) async fn relay(
        &self,
        client: &mut TcpStream,
        ctx: &TenantContext,
        grant: &str,
        metrics: &Mutex<GatewayMetrics>,
    ) -> Result<bool> {
        if ctx.tenant_id().is_local()
            || !matches!(ctx.grant_provider.as_deref(), Some("openai" | "anthropic"))
        {
            return Ok(false);
        }
        let (active, peers) = {
            let state = metrics.lock().unwrap_or_else(|e| e.into_inner());
            (state.cancellations.clone(), state.phone_peers.clone())
        };
        if active
            .live_progress(ctx.tenant_id().as_key(), self.session, self.turn)
            .is_some()
        {
            return Ok(false);
        }
        let unavailable = (
            "503 Service Unavailable",
            "text/plain",
            "turn owner unavailable",
        );
        let (status, kind, body) = match self.operation {
            Operation::Interleave(raw) => {
                match self.pending(ctx).await {
                    Ok(false) => return Ok(false),
                    Ok(true) => (),
                    Err(_) => {
                        respond(
                            client,
                            unavailable.0,
                            unavailable.1,
                            unavailable.2.as_bytes(),
                        )
                        .await?;
                        return Ok(true);
                    }
                }
                let Ok(input) = cancellation::interleave_input(raw) else {
                    // Local validation produces the original error, without a relay.
                    return Ok(false);
                };
                match peers
                    .send(
                        ctx,
                        self.session,
                        self.turn,
                        grant,
                        Some(Write::Interleave(input)),
                    )
                    .await
                {
                    Reply::Queued => ("202 Accepted", "application/json", r#"{"queued":true}"#),
                    Reply::Rejected => ("400 Bad Request", "text/plain", "invalid interleave"),
                    Reply::Missing if matches!(self.pending(ctx).await, Ok(false)) => {
                        ("409 Conflict", "text/plain", "turn not running")
                    }
                    _ => unavailable,
                }
            }
            Operation::Read(mode) => {
                match peers
                    .read_live(ctx, self.session, self.turn, grant, mode)
                    .await
                {
                    Ok(Some(progress)) => {
                        if matches!(mode, ReadMode::DirectResult { .. }) {
                            turns::respond_snapshot(client, progress, false, self.receipts).await?;
                        } else {
                            respond(
                                client,
                                "200 OK",
                                "application/json",
                                &serde_json::to_vec(&progress)?,
                            )
                            .await?;
                        }
                        return Ok(true);
                    }
                    // Committed replies live on the shared volume. Let the local
                    // handler check the exact ID and project this caller's opt-ins.
                    Ok(None) if matches!(self.pending(ctx).await, Ok(false)) => return Ok(false),
                    _ => unavailable,
                }
            }
        };
        respond(client, status, kind, body.as_bytes()).await?;
        Ok(true)
    }
}
