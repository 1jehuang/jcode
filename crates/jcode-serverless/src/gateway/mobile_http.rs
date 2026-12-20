//! The phone is a client of the tenant runtime, not a workspace relay. Only
//! explicit sandbox use during a live turn contacts the sandbox broker.
use super::*;
use crate::CredentialTransport;
use jcode_harness_api::{ApiEvent, ApiRequest, ErrorCode};
use std::sync::Weak;

// This request has no daemon hello. A missing capability header must not
// grant anything, even for an established account or reattached session.
pub(super) fn inline_html_requested(caps: Option<&str>) -> bool {
    caps.is_some_and(|raw| raw.split(',').any(|token| token.trim() == "inline_html.v1"))
}

#[test]
fn inline_html_requires_an_exact_mobile_request_capability() {
    assert!(inline_html_requested(Some(
        "turns.v1, inline_html.v1,turns.recovery.v1"
    )));
    for caps in [
        None,
        Some(""),
        Some("inline_html.v10"),
        Some("not_inline_html.v1"),
        Some("turns.v1"),
    ] {
        assert!(!inline_html_requested(caps));
    }
}

pub(super) struct Submission {
    pub(super) inline_html: bool,
    pub(super) account: Option<SecretString>,
    pub(super) turn_id: Option<String>,
    pub(super) client_version: Option<String>,
    pub(super) client_os: Option<&'static str>,
    pub(super) stream: bool,
}

/// A non-serializable capability for one live request. The bearer belongs only
/// to the HTTP request, never a checkpoint, agent, worker, or session cache.
/// A retained tool cannot resurrect a finished turn's authority.
#[derive(Debug, Clone)]
pub struct MobileWorkspace {
    account: Weak<SecretString>,
    tenant: TenantId,
    session_id: String,
    scoped_session: String,
    origin: WorkspaceOrigin,
}

#[derive(Debug, Clone)]
enum WorkspaceOrigin {
    Native,
    Mobile { directory: Option<String> },
}

impl MobileWorkspace {
    pub(super) fn native(ctx: &TenantContext, session: &str, account: &Arc<SecretString>) -> Self {
        Self {
            account: Arc::downgrade(account),
            tenant: ctx.tenant_id().clone(),
            session_id: session.to_owned(),
            scoped_session: ctx.execution_scope(session),
            origin: WorkspaceOrigin::Native,
        }
    }

    pub(crate) fn owns(&self, tenant: &TenantId, session: &str) -> bool {
        &self.tenant == tenant && self.session_id == session
    }

    pub(crate) fn is_mobile(&self) -> bool {
        matches!(self.origin, WorkspaceOrigin::Mobile { .. })
    }

    /// A retained tool or context cannot authorize work after the HTTP turn.
    pub fn is_live(&self) -> bool {
        self.account.strong_count() != 0
    }

    pub fn tenant(&self) -> &TenantId {
        &self.tenant
    }

    pub fn session(&self) -> &str {
        &self.scoped_session
    }

    /// Unscoped, validated ID for matching a chat-specific device share.
    pub fn mobile_id(&self) -> Option<&str> {
        self.is_mobile().then_some(self.session_id.as_str())
    }

    pub fn directory(&self) -> &str {
        match &self.origin {
            WorkspaceOrigin::Native => "/home/jcode",
            WorkspaceOrigin::Mobile { directory } => directory.as_deref().unwrap_or("/home/jcode"),
        }
    }

    /// Only the server-side sandbox connector calls this. The broker
    /// enforces enrollment, ownership, launch budgets and one active task per
    /// account. No caller-supplied URL, role, task options or forwarded grants.
    pub async fn admit(&self, public_key: &str) -> Result<Option<serde_json::Value>> {
        let Some(account) = self.account.upgrade() else {
            anyhow::bail!("Sandbox authorization expired. Start a new turn.");
        };
        let unavailable = || anyhow::anyhow!("The sandbox service is temporarily unavailable.");
        let client = reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| unavailable())?;
        let request = client
            .post("https://api.jcode.sh/v1/cloud/execution/connect")
            .bearer_auth(account.expose())
            .json(&serde_json::json!({"public_key": public_key}));
        // An in-flight broker call must not extend the lifetime of other tools.
        drop(account);
        let response = request.send().await.map_err(|_| unavailable())?;
        let status = response.status().as_u16();
        match status {
            200 | 202 => (),
            401 | 403 => anyhow::bail!("Sandbox access is not enabled for this account."),
            409 => anyhow::bail!(
                "Another device holds this workspace. Wait for it to disconnect before starting a sandbox."
            ),
            429 => anyhow::bail!("The sandbox startup limit was reached. Try again later."),
            _ => return Err(unavailable()),
        }
        let value = bounded_json(response).await.ok_or_else(unavailable)?;
        match (status, value["state"].as_str()) {
            (202, Some("starting")) => Ok(None),
            (200, Some("ready")) => Ok(Some(value)),
            _ => Err(unavailable()),
        }
    }
}

async fn bounded_json(mut response: reqwest::Response) -> Option<serde_json::Value> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > 64 * 1024 {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).ok()
}

async fn primary_slots(ctx: &TenantContext) -> Option<Vec<String>> {
    let CredentialTransport::AuthProxy { endpoint, grant } = ctx.transport() else {
        return None;
    };
    let host = endpoint.strip_prefix("http://").unwrap_or(endpoint);
    let response = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .ok()?
        .get(format!("http://{host}/v1/vault/providers"))
        .header(GRANT_HEADER, grant.expose())
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    let value = bounded_json(response).await?;
    Some(
        value["providers"]
            .as_array()?
            .iter()
            .filter_map(|s| s.as_str())
            .filter(|s| matches!(*s, "anthropic" | "openai"))
            .map(str::to_owned)
            .collect(),
    )
}

pub(super) async fn handle(
    stream: &mut TcpStream,
    ctx: &TenantContext,
    provider: &str,
    body: &[u8],
    handlers: GatewayHandlers,
    metrics: Arc<StdMutex<GatewayMetrics>>,
    submission: Option<Submission>,
) -> Result<()> {
    let (Some(models), Some(verify), Some(executor)) = (
        handlers.mobile_models,
        handlers.account_verifier,
        handlers.turn_executor,
    ) else {
        return respond(
            stream,
            "501 Not Implemented",
            "text/plain",
            b"direct cloud unavailable",
        )
        .await;
    };
    if !matches!(provider, "openai" | "anthropic") {
        return respond(
            stream,
            "403 Forbidden",
            "text/plain",
            b"hosted provider required",
        )
        .await;
    }
    let Ok(input) = serde_json::from_slice::<ApiRequest>(body) else {
        return respond(
            stream,
            "400 Bad Request",
            "text/plain",
            b"invalid cloud request",
        )
        .await;
    };
    let Some(Submission {
        inline_html,
        account,
        turn_id,
        stream: stream_events,
        client_version,
        client_os,
    }) = submission
    else {
        let slots = if matches!(
            input,
            ApiRequest::GetRuntimeInfo { .. }
                | ApiRequest::SetModel { .. }
                | ApiRequest::ListModels { .. }
        ) {
            primary_slots(ctx).await.unwrap_or_default()
        } else {
            Vec::new()
        };
        let active = metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancellations
            .clone();
        let ctx = ctx.clone();
        let provider = provider.to_owned();
        let result = tokio::task::spawn_blocking(move || {
            let routes = if slots.is_empty() {
                vec![]
            } else {
                models(&slots)
            };
            mobile::request(&ctx, &provider, input, &active, routes)
        })
        .await?;
        let output = result.unwrap_or_else(|error| {
            let (code, message) = if error.is::<mobile::UnknownSession>() {
                (ErrorCode::UnknownSession, "Cloud session not found.")
            } else {
                (
                    ErrorCode::InvalidRequest,
                    "Cloud request unavailable for this session.",
                )
            };
            serde_json::json!({"event": ApiEvent::Error { code, message: message.into() }})
        });
        return respond(
            stream,
            "200 OK",
            "application/json",
            &serde_json::to_vec(&output)?,
        )
        .await;
    };
    let Some(turn_id) = turn_id.filter(|id| id.len() == 36 && uuid::Uuid::parse_str(id).is_ok())
    else {
        return respond(
            stream,
            "400 Bad Request",
            "text/plain",
            b"invalid cloud turn id",
        )
        .await;
    };
    let Some(account) = account else {
        return respond(
            stream,
            "401 Unauthorized",
            "text/plain",
            b"account required",
        )
        .await;
    };
    let rate = handlers
        .max_turns_per_minute
        .unwrap_or(MAX_TURNS_PER_MINUTE);
    if !metrics
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .check_rate_limit(ctx.tenant_id().as_key(), rate)
    {
        return respond(
            stream,
            "429 Too Many Requests",
            "text/plain",
            b"tenant rate limit exceeded",
        )
        .await;
    }
    // A tenant grant and a workspace entitlement must never be spliced across
    // two accounts, even by the holder of both credentials.
    if verify(account.expose().to_owned()).await.as_ref().ok() != Some(ctx.tenant_id()) {
        return respond(
            stream,
            "403 Forbidden",
            "text/plain",
            b"cloud account mismatch",
        )
        .await;
    }
    let prepare_ctx = ctx.clone();
    let provider = provider.to_owned();
    let prepared =
        tokio::task::spawn_blocking(move || mobile::prepare_turn(&prepare_ctx, &provider, input))
            .await?;
    let Ok((id, mut request, directory)) = prepared else {
        return respond(
            stream,
            "400 Bad Request",
            "text/plain",
            b"invalid cloud message or provider",
        )
        .await;
    };
    if let Some(context) = &mut request.context {
        context.supports_inline_html = inline_html;
    }
    let owner = Arc::new(account);
    let mut ctx = ctx.clone();
    ctx.sandbox = Some(MobileWorkspace {
        account: Arc::downgrade(&owner),
        tenant: ctx.tenant_id().clone(),
        session_id: id.clone(),
        // External IDs cannot contain ':'. In particular, no reverse-attached
        // device (including an older mobile relay) can fill this worker slot.
        scoped_session: ctx.tenant_id().session_key(&format!("mobile::{id}")),
        origin: WorkspaceOrigin::Mobile { directory },
    });
    // Use the same durable checkpoint, quota, turn lease, cancellation and SSE
    // implementation as the CLI. The capability cannot survive a restart.
    handle_live_turn(
        stream,
        &ctx,
        &id,
        &serde_json::to_vec(&request)?,
        Some(&turn_id),
        client_version.as_deref(),
        client_os,
        handlers.turn_admission,
        Some(executor),
        None,
        stream_events,
        true,
        false,
        handoff::Headers::default(),
        None,
        metrics,
    )
    .await
}
