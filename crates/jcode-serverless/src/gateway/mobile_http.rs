//! The phone is a client of the tenant runtime, not a workspace relay. Only
//! explicit sandbox use during a live turn contacts the sandbox broker.
use super::*;
use crate::CredentialTransport;
use anyhow::Context;
use jcode_form_wire::{ATTACH_CAP, ATTACH_MIME, encode_attach};
use jcode_harness_api::{ApiEvent, ApiRequest, ErrorCode};
use std::sync::Weak;
use std::sync::atomic::{AtomicU64, Ordering};

mod renewal;
pub use renewal::AccountCheckUnavailable;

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
    pub(super) migration: handoff::Headers,
    pub(super) native: bool,
    pub(super) inbox: Option<continuity::inbox::Runtime>,
    pub(super) grant_expires: u64,
    pub(super) inline_html: bool,
    pub(super) github: bool,
    pub(super) account: Option<SecretString>,
    pub(super) turn_id: Option<String>,
    pub(super) client_version: Option<String>,
    pub(super) client_os: Option<&'static str>,
    pub(super) stream: Option<jcode_form_wire::Format>,
}

/// A non-serializable capability for one live request. The bearer belongs only
/// to the HTTP request, never a checkpoint, agent, worker, or session cache.
/// A retained tool cannot resurrect a finished turn's authority.
#[derive(Debug, Clone)]
pub struct MobileWorkspace {
    account: Weak<SecretString>,
    // Git credentials never inherit a renewal. All tools for this request
    // observe one computer lease, distinct from the inference proxy grant.
    grant_expires: u64,
    device_expires: Arc<AtomicU64>,
    pub(super) github: Weak<github::Access>,
    tenant: TenantId,
    session_id: String,
    scoped_session: String,
    origin: WorkspaceOrigin,
}

#[derive(Debug, Clone)]
enum WorkspaceOrigin {
    Native,
    Mobile {
        digest: Option<[u8; 32]>,
        directory: Option<String>,
        spoken_replies: bool,
    },
    // Retain the native conversation identity, never the native device slot
    // or any direct Cloud computer share (including --all-chats).
    Continuation(continuity::Base),
}

impl MobileWorkspace {
    pub(super) fn inbox(
        ctx: &TenantContext,
        session: &str,
        account: Weak<SecretString>,
        grant_expires: u64,
        base: continuity::Base,
    ) -> Self {
        Self {
            account,
            grant_expires,
            device_expires: Arc::new(AtomicU64::new(grant_expires)),
            github: Weak::new(),
            tenant: ctx.tenant_id().clone(),
            session_id: session.to_owned(),
            scoped_session: ctx.tenant_id().session_key(&format!("mobile::{session}")),
            origin: WorkspaceOrigin::Continuation(base),
        }
    }

    pub(super) fn native(
        ctx: &TenantContext,
        session: &str,
        account: &Arc<SecretString>,
        grant_expires: u64,
    ) -> Self {
        Self {
            account: Arc::downgrade(account),
            grant_expires,
            device_expires: Arc::new(AtomicU64::new(grant_expires)),
            github: Weak::new(),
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
        !matches!(self.origin, WorkspaceOrigin::Native)
    }

    pub(super) fn continuation(&self) -> Option<&continuity::Base> {
        match &self.origin {
            WorkspaceOrigin::Continuation(base) => Some(base),
            _ => None,
        }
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

    pub(super) fn session_id(&self) -> &str {
        &self.session_id
    }

    pub(super) fn device_authority(&self) -> workspace_access::Turn<'_> {
        workspace_access::Turn {
            tenant: self.tenant.as_key(),
            session: self.session(),
            live: self.is_live(),
            expires: self.device_expires.load(Ordering::Acquire),
        }
    }

    pub(super) fn git_authority(&self) -> workspace_access::Turn<'_> {
        let mut turn = self.device_authority();
        turn.expires = turn.expires.min(self.grant_expires);
        turn
    }

    pub fn device_authorized(&self) -> bool {
        self.device_authority().active(now_unix_s())
    }

    pub fn permits_selection(&self, current: Option<&Self>, env_allowed: bool) -> bool {
        self.device_authority().permits_selection(
            env_allowed,
            current.is_some_and(|other| self.same_turn(other)),
            now_unix_s(),
        )
    }

    /// A second HTTP turn, even in the same chat with the same bearer bytes,
    /// cannot reuse an env tool or selection captured from the first.
    pub fn same_turn(&self, other: &Self) -> bool {
        self.device_authority().same(
            &other.device_authority(),
            self.account.ptr_eq(&other.account),
        )
    }

    /// Unscoped, validated ID for matching a chat-specific device share.
    pub fn mobile_id(&self) -> Option<&str> {
        matches!(self.origin, WorkspaceOrigin::Mobile { .. }).then_some(self.session_id.as_str())
    }

    pub fn spoken_replies(&self) -> bool {
        self.is_live()
            && matches!(
                self.origin,
                WorkspaceOrigin::Mobile {
                    spoken_replies: true,
                    ..
                }
            )
    }

    /// Only the submitting phone's live response can carry speech. No reverse
    /// worker, selected computer, checkpoint or history reader can acquire it.
    pub fn speech_sink(&self) -> Option<impl Fn(&str) -> bool + Send + Sync + use<>> {
        if !self.spoken_replies() {
            return None;
        }
        let owner = self.account.clone();
        let progress = Arc::downgrade(&cancellation::current_progress()?);
        Some(move |text: &str| {
            let Some(progress) = progress.upgrade() else {
                return false;
            };
            owner.strong_count() != 0 && progress.update(|p| p.queue_speech(text))
        })
    }

    pub(super) fn handoff(&self) -> Option<handoff::Mobile> {
        match &self.origin {
            WorkspaceOrigin::Mobile {
                digest: Some(digest),
                directory,
                spoken_replies: false,
            } if self.is_live() && self.github.strong_count() == 0 => Some(handoff::Mobile {
                digest: *digest,
                directory: directory.clone(),
            }),
            _ => None,
        }
    }

    pub fn directory(&self) -> &str {
        match &self.origin {
            WorkspaceOrigin::Native | WorkspaceOrigin::Continuation(_) => "/home/jcode",
            WorkspaceOrigin::Mobile { directory, .. } => {
                directory.as_deref().unwrap_or("/home/jcode")
            }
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
        let value = bounded_json(response).await.map_err(|_| unavailable())?;
        match (status, value["state"].as_str()) {
            (202, Some("starting")) => Ok(None),
            (200, Some("ready")) => Ok(Some(value)),
            _ => Err(unavailable()),
        }
    }
}

pub(super) async fn bounded_json(response: reqwest::Response) -> Result<serde_json::Value> {
    limited_json(response, 64 * 1024).await
}

pub(super) async fn limited_json(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<serde_json::Value> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            chunk.len() <= limit - bytes.len(),
            "oversize metadata reply"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&bytes)?)
}

pub(super) async fn vault_metadata(
    ctx: &TenantContext,
    resource: &'static str,
) -> Result<serde_json::Value> {
    let CredentialTransport::AuthProxy { endpoint, grant } = ctx.transport() else {
        anyhow::bail!("missing auth proxy transport");
    };
    let host = endpoint.strip_prefix("http://").unwrap_or(endpoint);
    let response = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()?
        .get(format!("http://{host}/v1/vault/{resource}"))
        .header(GRANT_HEADER, grant.current()?.expose())
        .send()
        .await?;
    anyhow::ensure!(
        response.status() == reqwest::StatusCode::OK,
        "vault metadata unavailable"
    );
    bounded_json(response).await
}

async fn primary_slots(ctx: &TenantContext) -> Vec<String> {
    // Discovery is optional. Never advertise a model for an unverified slot.
    let Ok(value) = vault_metadata(ctx, "providers").await else {
        return Vec::new();
    };
    let Some(providers) = value["providers"].as_array() else {
        return Vec::new();
    };
    providers
        .iter()
        .filter_map(|s| s.as_str())
        .filter(|s| matches!(*s, "anthropic" | "openai"))
        .map(str::to_owned)
        .collect()
}

fn validated_routing(
    snapshot: serde_json::Value,
) -> Option<jcode_provider_core::VaultRoutingManifest> {
    #[derive(serde::Deserialize)]
    struct Snapshot {
        routing_revision: u64,
        routing: jcode_provider_core::VaultRoutingManifest,
    }
    // The shared manifest has defaults for legacy uploads. Do not infer a
    // supported version when a read-only proxy response omits it.
    snapshot["routing"]["version"].as_u64()?;
    let Ok(Snapshot {
        routing_revision,
        routing,
    }) = serde_json::from_value(snapshot)
    else {
        return None;
    };
    if routing_revision == 0 || crate::auth_proxy::validate_routes(&routing).is_err() {
        return None;
    }
    Some(routing)
}

// The phone's discovery grant is not a model selection. Choose only the
// provider for a blank chat, before any prompt exists. Never fetch a login,
// infer pool membership from storage, or turn a named slot into a default.
fn initial_provider(snapshot: serde_json::Value, now_ms: u64) -> Option<String> {
    let routing = validated_routing(snapshot)?;
    // Only a primary slot can back a mobile grant. When it participates in
    // automatic routing, the executor can serve a ready sibling in its pool
    // even while that primary is cooling down. Never select the sibling by ID.
    let providers: HashSet<_> = routing
        .routes
        .iter()
        .filter(|route| {
            route.slot == route.provider
                && route.auto_switch
                && matches!(route.provider.as_str(), "anthropic" | "openai")
                && account_oauth_mode(&route.provider, &route.account_key).is_ok()
        })
        .map(|route| route.provider.as_str())
        .collect();
    routing
        .ordered_failover_routes(now_ms)
        .into_iter()
        .find(|route| {
            providers.contains(route.provider.as_str())
                && account_oauth_mode(&route.provider, &route.account_key).is_ok()
        })
        .map(|route| route.provider.clone())
}

#[test]
fn blank_chats_only_consider_eligible_mobile_defaults() {
    use serde_json::json;
    let mut snapshot = json!({"routing_revision":7, "routing":{
        "version":1, "failover_enabled":true, "routes":[
            {"provider":"worker", "slot":"worker", "account_key":"worker", "auto_switch":true},
            {"provider":"openai", "slot":"openai#2", "account_key":"openai:other", "auto_switch":true},
            {"provider":"openai", "slot":"openai", "account_key":"openai-api", "auto_switch":false},
            {"provider":"anthropic", "slot":"anthropic", "account_key":"claude:plan", "auto_switch":true,
             "priority":2, "known_exhausted":true, "quota_reset_unix_ms":100, "unavailable_until_unix_ms":200}
        ]
    }});
    assert_eq!(initial_provider(snapshot.clone(), 150), None);
    assert_eq!(
        initial_provider(snapshot.clone(), 200).as_deref(),
        Some("anthropic")
    );
    snapshot["routing"]["routes"][2]["known_exhausted"] = true.into();
    snapshot["routing"]["routes"][2]["auto_switch"] = true.into();
    assert_eq!(
        initial_provider(snapshot.clone(), 200).as_deref(),
        Some("openai")
    );
    snapshot["routing"]["failover_enabled"] = false.into();
    assert_eq!(initial_provider(snapshot.clone(), 200), None);
    snapshot["routing"]["failover_enabled"] = true.into();
    for version in [json!(null), json!(2)] {
        snapshot["routing"]["version"] = version;
        assert_eq!(initial_provider(snapshot.clone(), 200), None);
    }
    snapshot["routing"]["version"] = 1.into();
    snapshot["routing"]["routes"][1]["slot"] = "openai".into();
    assert_eq!(initial_provider(snapshot, 200), None);
}

// A negotiated second reply must use the very same tenant, discovery,
// selection preview and store checks as a standalone GetRuntimeInfo.
async fn metadata(
    ctx: &TenantContext,
    provider: &str,
    input: ApiRequest,
    active: Arc<cancellation::TurnCancellations>,
    models: fn(&[String]) -> Vec<jcode_harness_api::ModelRouteInfo>,
    oauth: Option<MobileOAuth>,
) -> Result<serde_json::Value> {
    // The full runtime check runs on attach and after a selection. Read
    // both metadata endpoints concurrently. Passive Info never calls either.
    let (slots, routing) = match &input {
        ApiRequest::GetRuntimeInfo { .. } if oauth.is_some() => {
            let (slots, snapshot) =
                tokio::join!(primary_slots(ctx), vault_metadata(ctx, "routing"));
            let routing = match snapshot {
                Ok(data) => validated_routing(data),
                Err(_) => None, // Discovery is optional. Never infer a login on failure.
            };
            (slots, routing)
        }
        ApiRequest::GetRuntimeInfo { .. }
        | ApiRequest::SetModel { .. }
        | ApiRequest::ListModels { .. } => (primary_slots(ctx).await, None),
        _ => (Vec::new(), None),
    };
    // Save and report the same provider. Mobile exchanges a matching
    // tenant grant before submission. Older proxies keep the old default.
    let provider = if matches!(input, ApiRequest::CreateSession { .. })
        && let Ok(snapshot) = vault_metadata(ctx, "routing").await
    {
        initial_provider(snapshot, now_unix_s().saturating_mul(1000))
    } else {
        None
    }
    .unwrap_or_else(|| provider.to_owned());
    let worker = ctx.clone();
    let result = tokio::task::spawn_blocking(move || {
        let routes = if slots.is_empty() {
            vec![]
        } else {
            models(&slots)
        };
        mobile::request(&worker, &provider, input, &active, routes)
    })
    .await?;
    let mut output = result.unwrap_or_else(|error| {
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
    // Only the saved provider in a successful reply identifies the route.
    // The nested method is a selection, not the top-level serving receipt:
    // never pin an account, fabricate a price or overwrite actual usage.
    if let (Some(routing), Some(resolve)) = (routing, oauth)
        && output.get("auth_method").is_none()
        && let Some(provider) = output["provider"].as_str()
        && let Ok(Some(preview)) = ctx
            .store()
            .with_account_health(false, || resolve(ctx.store(), &routing, provider))
            .await
    {
        match preview {
            MobileAccountPreview::ApiKey => output["event"]["auth_method"] = "api_key".into(),
            MobileAccountPreview::OAuth(mask) => {
                output["event"]["auth_method"] = "oauth".into();
                if let Some(mask) = mask
                    && jcode_provider_core::account_routing::valid_masked_email(&mask)
                {
                    output["selected_account_masked_email"] = mask.into();
                }
            }
        }
    }
    Ok(output)
}

#[expect(
    clippy::too_many_arguments,
    reason = "HTTP dispatch entry point: the header state is already paired, and bundling further would push the caller past its code-size budget"
)]
pub(super) async fn handle(
    stream: &mut TcpStream,
    ctx: &TenantContext,
    provider: &str,
    body: &[u8],
    handlers: GatewayHandlers,
    metrics: Arc<StdMutex<GatewayMetrics>>,
    (caps, grant_expiry): (Option<&str>, u64),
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
    let Some(Submission {
        migration,
        native,
        inbox,
        grant_expires,
        inline_html,
        github,
        account,
        turn_id,
        stream: stream_events,
        client_version,
        client_os,
    }) = submission
    else {
        let Ok(input) = serde_json::from_slice::<ApiRequest>(body) else {
            return respond(
                stream,
                "400 Bad Request",
                "text/plain",
                b"invalid cloud request",
            )
            .await;
        };
        let active = metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancellations
            .clone();
        let request = |input| {
            metadata(
                ctx,
                provider,
                input,
                active.clone(),
                models,
                handlers.mobile_oauth,
            )
        };
        let bundle = matches!(
            input,
            ApiRequest::CreateSession { .. } | ApiRequest::AttachSession { .. }
        ) && caps
            .is_some_and(|raw| raw.split(',').any(|cap| cap.trim() == ATTACH_CAP));
        // Mobile only uses observations younger than one second, including
        // network time. Budget optional discovery, never the mutation itself.
        let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
        let output = request(input).await?;
        let json = serde_json::to_vec(&output)?;
        // Never retry a create. If the saved provider differs from the grant,
        // the session is busy, or runtime discovery fails, return the ordinary
        // first reply. The client will issue its normal authenticated read.
        if bundle
            && output["provider"] == provider
            && output["event"]["session"]["status"] == "idle"
            && output.get("active_turn_id").is_none()
            && let Some(id) = output["event"]["session"]["session_id"].as_str()
            && now_unix_s() < grant_expiry
            && tokio::time::Instant::now() < deadline
            && let Ok(Ok(runtime)) = tokio::time::timeout_at(
                deadline,
                request(ApiRequest::GetRuntimeInfo {
                    session_id: id.to_owned(),
                }),
            )
            .await
            && runtime["provider"] == provider
            && runtime["event"]["session_id"] == id
            && active
                .active_turn_id(ctx.tenant_id().as_key(), id)
                .is_none()
            && now_unix_s() < grant_expiry
            && let Ok(bytes) = encode_attach(&json, &serde_json::to_vec(&runtime)?)
            && bytes.len() <= MAX_BODY_BYTES
        {
            return respond(stream, "200 OK", ATTACH_MIME, &bytes).await;
        }
        return respond(stream, "200 OK", "application/json", &json).await;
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
    let verified = verify(account.expose().to_owned()).await;
    if !workspace_access::authenticated(
        ctx.tenant_id().as_key(),
        match &verified {
            Ok(id) => Some(id.as_key()),
            Err(_) => None,
        },
    ) {
        return respond(
            stream,
            "403 Forbidden",
            "text/plain",
            b"cloud account mismatch",
        )
        .await;
    }
    // The envelope is an HTTP-only side channel. Only the original inner
    // request can reach prepare_turn, the checkpoint, the SDK or a provider.
    let (body, access) = if github {
        let relay = metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .github
            .clone();
        let Some((inner, access)) = relay.open(body) else {
            return respond(
                stream,
                "400 Bad Request",
                "text/plain",
                b"invalid GitHub envelope",
            )
            .await;
        };
        (inner, Some(access))
    } else {
        (body, None)
    };
    if let Some(runtime) = inbox {
        return runtime
            .post(
                stream,
                ctx,
                body,
                turn_id,
                grant_expires,
                account,
                access,
                inline_html,
            )
            .await;
    }
    let prepared = if native {
        continuity::message(provider, body)
            .await
            .map(|(id, req, base)| (id, req, WorkspaceOrigin::Continuation(base)))
    } else {
        let Ok(input) = serde_json::from_slice::<ApiRequest>(body) else {
            return respond(
                stream,
                "400 Bad Request",
                "text/plain",
                b"invalid cloud request",
            )
            .await;
        };
        let prepare_ctx = ctx.clone();
        let provider = provider.to_owned();
        let spoken_replies = stream_events.is_some()
            && caps.is_some_and(|header| {
                header
                    .split(',')
                    .any(|cap| cap.trim() == capabilities::CAP_MOBILE_VOICE_V1)
            });
        let digest = migration
            .enabled
            .then(|| handoff::Mobile::digest(body, inline_html));
        let receipt = migration.resume.clone();
        let attempt = turn_id.clone();
        tokio::task::spawn_blocking(move || {
            if let Some(receipt) = receipt {
                let ApiRequest::SendMessage { session_id, .. } = input else {
                    anyhow::bail!("missing original message");
                };
                let (req, directory) = handoff::Mobile::prepare(
                    &prepare_ctx,
                    &session_id,
                    &attempt,
                    &receipt,
                    grant_expires,
                    digest.context("missing mobile digest")?,
                )?;
                return Ok((session_id, req, directory));
            }
            mobile::prepare_turn(&prepare_ctx, &provider, input)
        })
        .await?
        .map(|(id, req, directory)| {
            (
                id,
                req,
                WorkspaceOrigin::Mobile {
                    digest,
                    directory,
                    spoken_replies,
                },
            )
        })
    };
    let Ok((id, mut request, origin)) = prepared else {
        if migration.resume.is_some() {
            return respond(
                stream,
                "409 Conflict",
                "text/plain",
                b"invalid or unavailable handoff",
            )
            .await;
        }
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
    let mut workspace = MobileWorkspace {
        account: Arc::downgrade(&owner),
        grant_expires,
        device_expires: Arc::new(AtomicU64::new(grant_expires)),
        github: Weak::new(),
        tenant: ctx.tenant_id().clone(),
        session_id: id.clone(),
        // External IDs cannot contain ':'. In particular, no reverse-attached
        // device (including an older mobile relay) can fill this worker slot.
        scoped_session: ctx.tenant_id().session_key(&format!("mobile::{id}")),
        origin,
    };
    // Bind only after the authenticated message yields its actual scoped session.
    // No tool, warm guest, or pending upload owns the turn's strong reference.
    let _git = access.map(|credentials| credentials.bind(&mut workspace));
    ctx.sandbox = Some(workspace);
    // Use the same durable checkpoint, quota, turn lease, cancellation and SSE
    // implementation as the CLI. The capability cannot survive a restart.
    handle_live_turn(
        Some(stream),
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
        migration,
        None,
        metrics,
    )
    .await
}
