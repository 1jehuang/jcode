//! The native inbox accepts user input, not a turn or a replacement history.
//! Persist a scoped FIFO before acknowledging. Run the head through ordinary
//! native admission only when its exact predecessor commits. A lost HTTP
//! response never cancels the task or gives either side permission to replay.
use super::*;
use crate::gateway::{
    FIXED_PROXY_GRANT_TTL_SECS, GatewayHandlers, GatewayMetrics, MAX_BODY_BYTES, MobileWorkspace,
    SecretString, TenantGrantSigner, TenantId, TurnAdmission, TurnExecutor, TurnRequest, github,
    mobile_http, now_unix_s, oplog, respond, turns,
};
use anyhow::Context;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpStream;

mod store;
use store::{Admission, Owner, State, Store};
mod dispatch;

pub(in crate::gateway) const PATH: &str = "/v1/mobile/native-inbox";

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn valid_turn(turn: &str) -> bool {
    uuid::Uuid::parse_str(turn).is_ok_and(|id| !id.is_nil() && id.to_string() == turn)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    session_id: String,
    content: String,
    #[serde(default)]
    images: Vec<(String, String)>,
}

async fn parse(body: &[u8], provider: &str) -> Result<(String, TurnRequest)> {
    ensure!(
        body.trim_ascii_start().starts_with(b"{"),
        "expected a message object"
    );
    let input: Input = serde_json::from_slice(body)?;
    ensure!(native_id(&input.session_id), "invalid native session");
    let mut request = submit::user_message(provider, input.content, input.images).await?;
    request.guard_chat_keys().map_err(anyhow::Error::msg)?;
    Ok((input.session_id, request))
}

/// Server-only dependencies, never serialized. Only the gateway can select the
/// provider, using a tenant-owned native checkpoint, not an input field.
#[derive(Clone)]
pub(in crate::gateway) struct Runtime {
    root: PathBuf,
    proxy: String,
    signer: TenantGrantSigner,
    admission: Option<TurnAdmission>,
    executor: TurnExecutor,
    metrics: Arc<Mutex<GatewayMetrics>>,
    #[cfg(test)]
    check: Option<fn(&str, &str) -> Result<bool>>,
}

impl Runtime {
    pub(in crate::gateway) fn new(
        root: &std::path::Path,
        proxy: &str,
        signer: &TenantGrantSigner,
        handlers: &GatewayHandlers,
        metrics: &Arc<Mutex<GatewayMetrics>>,
    ) -> Option<Self> {
        handlers.account_verifier.as_ref()?;
        handlers.mobile_models?;
        Some(Self {
            root: root.to_owned(),
            proxy: proxy.to_owned(),
            signer: signer.clone(),
            admission: handlers.turn_admission.clone(),
            executor: handlers.turn_executor.clone()?,
            metrics: metrics.clone(),
            #[cfg(test)]
            check: handlers.inbox_check,
        })
    }

    /// The same grant + verified bearer pair as a native phone turn. The
    /// caller has already validated tenant ownership and opened any GitHub
    /// envelope. Only the inner, strictly typed user message reaches disk.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::gateway) async fn post(
        self,
        stream: &mut TcpStream,
        ctx: &TenantContext,
        body: &[u8],
        turn: String,
        expires: u64,
        account: SecretString,
        github: Option<github::Credentials>,
        inline_html: bool,
    ) -> Result<()> {
        if !valid_turn(&turn) || expires <= now_unix_s() {
            return respond(
                stream,
                "400 Bad Request",
                "text/plain",
                b"invalid inbox request",
            )
            .await;
        }
        let Ok((session, _)) = parse(
            body,
            ctx.grant_provider.as_deref().context("missing scope")?,
        )
        .await
        else {
            return respond(
                stream,
                "400 Bad Request",
                "text/plain",
                b"invalid inbox message",
            )
            .await;
        };
        let store = Store::new(ctx.store(), &session)?;
        let data = body.to_owned();
        let receipt = turn.clone();
        let scoped = ctx.clone();
        let admission = tokio::task::spawn_blocking(move || {
            let result = store.enqueue(&scoped, turn, &data, expires, inline_html)?;
            Ok::<_, anyhow::Error>((store, result))
        })
        .await?;
        let Ok((store, admission)) = admission else {
            return respond(
                stream,
                "503 Service Unavailable",
                "text/plain",
                b"inbox storage unavailable",
            )
            .await;
        };
        let state = match admission {
            Admission::New(owner) => {
                // Spawn before writing: even a reset during the 202 cannot
                // strand a durably accepted message in the request handler.
                self.start(
                    ctx.tenant_id().clone(),
                    store,
                    owner,
                    Some(Arc::new(account)),
                    github,
                );
                State::Queued
            }
            Admission::Existing(state) => state,
            Admission::Conflict => {
                return respond(stream, "409 Conflict", "text/plain", b"inbox conflict").await;
            }
            Admission::Missing => {
                return respond(
                    stream,
                    "404 Not Found",
                    "text/plain",
                    b"no native checkpoint",
                )
                .await;
            }
            Admission::Full => {
                return respond(stream, "429 Too Many Requests", "text/plain", b"inbox full").await;
            }
        };
        respond(
            stream,
            "202 Accepted",
            "application/json",
            &wire(ctx, &session, &receipt, state)?,
        )
        .await
    }
}

fn wire(ctx: &TenantContext, session: &str, turn: &str, state: State) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&serde_json::json!({
        "tenant_id": ctx.tenant_id().as_key(), "session_id":session,"turn_id":turn,"state":state,
    }))?)
}

/// Read-only, exact-ID reconciliation after a dropped acknowledgement. No
/// prompt or account data, no writes, no lease acquisition or worker wakeup.
pub(in crate::gateway) async fn receipt(
    stream: &mut TcpStream,
    ctx: &TenantContext,
    session: &str,
    turn: &str,
) -> Result<()> {
    if !native_id(session) || !valid_turn(turn) {
        return respond(stream, "404 Not Found", "text/plain", b"no receipt").await;
    }
    let store = Store::new(ctx.store(), session)?;
    let Some(mut state) = store.state(turn)? else {
        return respond(stream, "404 Not Found", "text/plain", b"no receipt").await;
    };
    if state == State::Queued
        && let Some(cp) = checkpoint(ctx, session)?
    {
        if pending_turn(&cp) == Some(turn) && observe::other_owner(ctx, session)? {
            state = State::Running;
        }
    }
    observe::respond_private(stream, &wire(ctx, session, turn, state)?).await
}
