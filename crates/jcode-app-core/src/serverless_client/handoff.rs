//! A completed handoff, never a transport failure, authorizes continuation.
use super::credential_lifecycle::sandbox;
use super::*;
use futures::TryStreamExt;
use jcode_serverless::gateway::{
    LiveTurnProgress, RESPONSE_USAGE_HEADER, ResponseUsage, SERVING_MODEL_HEADER,
    SESSION_API_COST_HEADER, TurnRequest,
};
use reqwest::StatusCode;

#[path = "receipt.rs"]
mod receipt;
pub(super) use receipt::exact_reply;

pub(super) struct NativeTurn<'a> {
    pub local_input: Option<&'a continuity::LocalInput>,
    pub execution: &'a exec_worker::ExecutionWorker,
    pub generation: u64,
    pub grant_lifecycle: Option<&'a credential_lifecycle::GrantLifecycle>,
    pub progress: &'a ProgressSender,
    pub interleaves: Option<&'a InterleaveForwarder>,
}

#[derive(serde::Deserialize)]
pub(super) struct FinishedTurn {
    pub response: String,
    pub served_account: Option<String>,
    pub served_model: Option<String>,
    pub response_usage: Option<ResponseUsage>,
    #[serde(
        default,
        deserialize_with = "jcode_provider_core::deserialize_session_api_cost"
    )]
    pub session_api_cost: Option<SessionApiCost>,
}

impl FinishedTurn {
    /// Counter layout describes the native transport, never the model id. A
    /// delegated worker has its own local evidence and cannot use this path.
    pub(super) fn native_usage(&self, provider: &str) -> Option<ResponseUsage> {
        let mut usage = self.response_usage?;
        let model = self.served_model.as_deref()?;
        if !matches!(provider, "openai" | "anthropic")
            || !jcode_serverless::gateway::valid_served_model(model)
            || !exact_route::compatible(provider, None, model)
            || usage.is_empty()
        {
            return None;
        }
        let layout = jcode_provider_core::input_includes_cache(provider)?;
        if usage
            .input_includes_cache
            .is_some_and(|included| included != layout)
        {
            return None;
        }
        usage.input_includes_cache = Some(layout);
        Some(usage)
    }
}

pub(super) enum TurnOutcome {
    Finished(FinishedTurn),
    Handoff { token: String, reverify: bool },
    // Only the original HTTP response can produce this, never JSON, SSE,
    // a result lookup, a provider error or a failed continuation.
    UploadRefused,
}

impl TurnOutcome {
    pub(super) fn parse(status: StatusCode, body: &str) -> Result<Self> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Handoff {
            handoff: String,
            #[serde(default)]
            reverify_workspace: bool,
        }
        anyhow::ensure!(
            status == StatusCode::OK,
            "hosted turn outcome unknown: unexpected turn response status"
        );
        // Deserialize the original bytes into the chosen shape to catch
        // duplicate fields, which a Value alone would silently overwrite.
        let value: serde_json::Value = serde_json::from_str(body)
            .context("hosted turn outcome unknown: unreadable turn response")?;
        anyhow::ensure!(
            value.is_object(),
            "hosted turn outcome unknown: malformed turn response"
        );
        if value.get("handoff").is_some() {
            let Handoff {
                handoff,
                reverify_workspace,
            } = serde_json::from_str(body)
                .context("hosted turn outcome unknown: ambiguous handoff")?;
            anyhow::ensure!(
                uuid::Uuid::parse_str(&handoff).is_ok() && handoff.len() == 36,
                "hosted turn outcome unknown: invalid handoff token"
            );
            return Ok(Self::Handoff {
                token: handoff,
                reverify: reverify_workspace,
            });
        }
        serde_json::from_str(body)
            .map(Self::Finished)
            .context("hosted turn outcome unknown: unreadable turn response")
    }
}

/// Legacy gateways can report an otherwise recoverable rejection on a later
/// inference, after earlier rounds have already run tools. Do not replay the
/// original turn, but preserve more specific stop reasons from newer gateways.
fn prevent_replay(error: anyhow::Error, reason: &'static str) -> anyhow::Error {
    if crate::network_retry::hosted_turn_stop(&error.to_string()).is_some() {
        error
    } else {
        error.context(format!("hosted turn outcome unknown: {reason}"))
    }
}

fn finish(
    request: &TurnRequest,
    status: StatusCode,
    body: String,
    observed: bool,
) -> Result<TurnOutcome> {
    anyhow::ensure!(
        status == StatusCode::OK || status.is_client_error() || status.is_server_error(),
        "hosted turn outcome unknown: unexpected turn response status"
    );
    // Older runtimes did not label reverse-channel failures. Agent-native
    // workers can also execute tools before the first progress event arrives.
    let worker_uncertain =
        request.provider == "worker"
            && !status.is_success()
            && body
                .trim()
                .strip_prefix("turn execution or persistence failed: ")
                .is_some_and(|reason| {
                    request.context.as_ref().is_some_and(|context| {
                        context.worker_owns_loop || context.worker_handles_tools
                    }) || reason.contains("inference worker disconnected")
                        || reason.contains("inference writer disconnected")
                        || reason.contains("no attached inference worker for session")
                });
    let result = turn_outcome(status, body);
    if worker_uncertain {
        result.map_err(|err| prevent_replay(err, "worker failed during turn execution"))
    } else if observed {
        result.map_err(|err| prevent_replay(err, "gateway failed after turn progress"))
    } else {
        result
    }
}

pub(super) async fn submit(
    gateway_url: &str,
    session_id: &str,
    grant: &str,
    request: TurnRequest,
    native: Option<&NativeTurn<'_>>,
) -> Result<FinishedTurn> {
    // Claim the session before a second daemon can attach a competing worker.
    let local = native.and_then(|n| n.local_input);
    let mut owner = match local {
        Some(input) => Some(input.owner()),
        None => in_flight::enter(gateway_url, session_id)?,
    };
    if let Some(input) = local {
        // Do not supersede an orphaned desktop turn. Its owner may have
        // disappeared while the gateway was still executing it.
        anyhow::ensure!(
            owner
                .as_mut()
                .is_some_and(|guard| matches!(guard.previous(), Ok(None))),
            continuity::UNVERIFIED
        );
        input.validate(session_id, gateway_url, grant)?;
    }
    // The preflight reconnect loop itself never issues a turn POST.
    let prepared;
    let (grant, progress_mode, mut initial) = if let Some(native) = native {
        prepared = native
            .prepare(gateway_url, session_id, grant, &request)
            .await?;
        (prepared.grant.as_str(), prepared.progress, Some(&prepared))
    } else {
        if let Some(context) = &request.context {
            conversation::require_context_support(
                gateway_url,
                Some(context),
                request.provider == "worker",
            )
            .await?;
        }
        // Standalone turns have no live progress consumer.
        (grant, conversation::ProgressMode::Stream, None)
    };
    let turn_id = uuid::Uuid::new_v4().to_string();
    let revision_supported = initial.is_some_and(|prepared| prepared.continuity);
    if let Some(input) = local {
        input.validate(session_id, gateway_url, grant)?;
        input.require_revision_support(revision_supported)?;
    }
    // Register Stop now. Its separate HTTP pool is only needed if it fires.
    let cancel = cancellation::register(
        gateway_url,
        session_id,
        grant,
        &turn_id,
        native
            .and_then(|turn| turn.grant_lifecycle)
            .map(|grants| (grants, request.provider.as_str())),
    );
    let recorded = owner.map(|owner| owner.record(&turn_id)).transpose()?;
    let turn = Submission {
        gateway_url,
        session_id,
        grant,
        turn_id: &turn_id,
        request,
        native,
        revision_supported,
        progress_mode,
        cancel,
        vault_sync: Default::default(),
        supersede_stale: recorded.as_ref().and_then(|(_, previous)| *previous),
    };
    let mut resume: Option<String> = None;
    let mut enrollment = initial.and_then(|p| p.sandbox);
    let mut reverify = None;
    let mut upload_retry = None;
    let mut tokens = std::collections::HashSet::new();
    loop {
        let result = turn
            .attempt(resume.as_deref(), initial.take(), reverify)
            .await;
        // In particular, a failed resume must not trigger the fresh-turn
        // missing-vault-account retry in ServerlessGatewayProvider::complete.
        let outcome = if resume.is_some() {
            result.map_err(|err| prevent_replay(err, "continuation failed"))?
        } else {
            result?
        };
        match outcome {
            TurnOutcome::UploadRefused => {
                // Nothing was admitted. Keep the reservation, Stop hook, ID and
                // immutable request. Never retry a second refusal or a handoff.
                anyhow::ensure!(resume.is_none(), continuity::UNVERIFIED);
                anyhow::ensure!(
                    upload_retry.is_none(),
                    crate::network_retry::SERVERLESS_UPLOAD_EXHAUSTED
                );
                upload_retry = Some(turn.prepare_upload_retry().await?);
                initial = upload_retry.as_ref();
                enrollment = initial.and_then(|p| p.sandbox);
            }
            TurnOutcome::Finished(result) => {
                if let Some(input) = local
                    && let Some((guard, _)) = recorded
                {
                    input.received(turn_id.clone(), revision_supported, guard);
                }
                return Ok(result);
            }
            TurnOutcome::Handoff {
                token,
                reverify: required,
            } => {
                // Only an originally enrolled client can prove the same local
                // login again. No new account, mobile command, or fallback.
                if required {
                    reverify = Some(enrollment.context(
                        "hosted turn outcome unknown: workspace reauthorization was not negotiated",
                    )?);
                } else {
                    enrollment = None;
                    reverify = None;
                }
                let native = native.context("hosted turn outcome unknown: unsolicited handoff")?;
                turn.check_cancelled()?;
                anyhow::ensure!(
                    tokens.insert(token.clone()),
                    "hosted turn outcome unknown: repeated handoff"
                );
                // Do this before starting the successor, not asynchronously in the
                // progress consumer. A legacy successor may never send a root RPC.
                if let Some(key) = turn
                    .request
                    .context
                    .as_ref()
                    .and_then(|ctx| ctx.inference_binding.as_deref())
                {
                    inference::reset_response_usage(key, session_id);
                }
                if native.progress.send(Progress::Handoff).await.is_err() {
                    crate::logging::debug("Handoff progress receiver closed");
                }
                let worker = native.execution;
                anyhow::ensure!(
                    worker.generation() == native.generation,
                    "hosted turn outcome unknown: execution workspace changed"
                );
                let sid = worker
                    .ensure_ready_for_turn(gateway_url, grant)
                    .await
                    .context("hosted turn outcome unknown: handoff worker attachment failed")?;
                anyhow::ensure!(
                    sid == session_id && worker.generation() == native.generation,
                    "hosted turn outcome unknown: execution workspace changed"
                );
                resume = Some(token);
            }
        }
    }
}

struct Submission<'a> {
    gateway_url: &'a str,
    session_id: &'a str,
    grant: &'a str,
    turn_id: &'a str,
    request: TurnRequest,
    native: Option<&'a NativeTurn<'a>>,
    revision_supported: bool,
    progress_mode: conversation::ProgressMode,
    cancel: cancellation::Registration,
    vault_sync: std::sync::OnceLock<()>,
    supersede_stale: Option<uuid::Uuid>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PostKind {
    Initial,
    WithoutDevice,
    Resume,
    WorkspaceResume,
}

impl PostKind {
    fn resumed(self) -> bool {
        matches!(self, Self::Resume | Self::WorkspaceResume)
    }
}

// Never reuse a connection to a draining gateway. A dedicated path prevents
// older servers ignoring a handoff token and replaying /turn. Credentials are
// request headers, not client defaults shared by progress or result lookups.
fn turn_post(
    gateway: &str,
    session: &str,
    kind: PostKind,
    scoped: bool,
    transport: Option<&prewarm::TurnClient>,
    input: Option<&continuity::LocalInput>,
    authorization: impl FnOnce() -> Option<reqwest::header::HeaderValue>,
) -> Result<(reqwest::Client, reqwest::RequestBuilder, String)> {
    use jcode_serverless::gateway::{CAP_ENV_SANDBOX_V1, CAPABILITIES_HEADER, valid_session_id};
    const BASE: &str = "turns.v1,turns.recovery.v1";
    // Even on the same TLS connection the edge can route to a different
    // executor. Never trust a legacy route to enforce a tool restriction.
    let transport = transport.filter(|_| !kind.resumed());
    let path = match (kind.resumed(), scoped) {
        (true, false) if kind == PostKind::WorkspaceResume => "workspace-resume",
        (true, true) if kind == PostKind::WorkspaceResume => "scoped-workspace-resume",
        (false, false) => "turn",
        (true, false) => "resume",
        (false, true) => "scoped-turn",
        (true, true) => "scoped-resume",
    };
    let url = format!(
        "{}/v1/sessions/{session}/{path}",
        gateway.trim_end_matches('/')
    );
    if kind != PostKind::Resume
        && gateway == DEFAULT_SERVERLESS_URL
        && valid_session_id(session)
        && let Some(bearer) = authorization()
        && let Some(client) = transport
            .and_then(prewarm::TurnClient::for_account)
            .or_else(|| match sandbox::direct_client() {
                Ok(client) => Some(client),
                Err(_) => {
                    // Never send the bearer via a proxy-capable fallback. Only
                    // a turn with a device can proceed without the sandbox.
                    crate::logging::debug("Sandbox direct client unavailable, withholding bearer");
                    None
                }
            })
    {
        let mut post = client
            .post(&url)
            .header(
                CAPABILITIES_HEADER,
                format!(
                    "{BASE},{CAP_ENV_SANDBOX_V1},{}",
                    jcode_serverless::gateway::upgrade::WORKSPACE
                ),
            )
            .header(reqwest::header::AUTHORIZATION, bearer);
        // Correlate only this authenticated native submission. Never put the
        // receipt on the shared client, in the turn body, or on a resume.
        if !kind.resumed()
            && let Some(command) = input.and_then(|input| input.mobile_command(session))
        {
            post = post.header("x-jcode-mobile-command", command.to_string());
        }
        return Ok((client, post, url));
    }
    anyhow::ensure!(
        kind != PostKind::WorkspaceResume,
        "hosted turn outcome unknown: could not reverify the original workspace login. Check the original chat before continuing."
    );
    anyhow::ensure!(
        kind != PostKind::WithoutDevice,
        "Device unavailable and sandbox authorization changed before submission. No turn was sent."
    );
    let client = match transport {
        Some(transport) => transport.http.clone(),
        None => build_client(gateway, None)?,
    };
    let post = client.post(&url).header(CAPABILITIES_HEADER, BASE);
    Ok((client, post, url))
}

// gateway::handle_request emits this fixed response before dispatch. Never
// interpret a nested SSE terminal, a provider error or an EOF-delimited prefix.
const BODY_REFUSAL: &str = "body read timeout";

fn body_refusal_headers(
    gateway: &str,
    kind: PostKind,
    status: StatusCode,
    headers: &reqwest::header::HeaderMap,
) -> bool {
    use reqwest::header::*;
    let exact = |name: HeaderName, value: &str| {
        let mut values = headers.get_all(name).iter();
        values.next().is_some_and(|v| v == value) && values.next().is_none()
    };
    let canonical = gateway == DEFAULT_SERVERLESS_URL;
    #[cfg(test)]
    let canonical = canonical || tests::upload::is_fixture(gateway);
    canonical
        && kind == PostKind::Initial
        && status == StatusCode::REQUEST_TIMEOUT
        && exact(CONTENT_TYPE, "text/plain")
        && exact(CONTENT_LENGTH, &BODY_REFUSAL.len().to_string())
        && !headers.contains_key(TRANSFER_ENCODING)
        && !headers.contains_key(CONTENT_ENCODING)
        && !headers.contains_key(CONTENT_RANGE)
}

fn confirmed_body_refusal(headers_match: bool, observed: bool, body: &str) -> bool {
    headers_match && !observed && body == BODY_REFUSAL
}

#[test]
fn preflight_body_refusal_requires_exact_first_post_receipt() {
    use reqwest::header::*;
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    headers.insert(CONTENT_LENGTH, HeaderValue::from_static("17"));
    let gateway = DEFAULT_SERVERLESS_URL;
    let initial = PostKind::Initial;
    let status = StatusCode::REQUEST_TIMEOUT;
    let matches = body_refusal_headers(gateway, initial, status, &headers);
    assert!(confirmed_body_refusal(matches, false, "body read timeout"));
    assert!(!confirmed_body_refusal(matches, true, BODY_REFUSAL));
    assert!(!confirmed_body_refusal(false, false, BODY_REFUSAL));
    for body in [
        "",
        "body read timeou",
        "body read timeout\n",
        "error: body read timeout",
        "read body timeout",
    ] {
        assert!(!confirmed_body_refusal(matches, false, body));
    }
    for kind in [PostKind::Resume, PostKind::WithoutDevice] {
        assert!(!body_refusal_headers(gateway, kind, status, &headers));
    }
    assert!(!body_refusal_headers(
        "https://example.org",
        initial,
        status,
        &headers
    ));
    assert!(!body_refusal_headers(
        gateway,
        initial,
        StatusCode::OK,
        &headers
    ));
    for (name, value) in [
        (CONTENT_TYPE, "text/event-stream"),
        (CONTENT_LENGTH, "18"),
        (TRANSFER_ENCODING, "chunked"),
        (CONTENT_ENCODING, "gzip"),
        (CONTENT_RANGE, "bytes 0-16/20"),
    ] {
        let mut bad = headers.clone();
        bad.insert(name, HeaderValue::from_static(value));
        assert!(!body_refusal_headers(gateway, initial, status, &bad));
    }
    headers.append(CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    assert!(!body_refusal_headers(gateway, initial, status, &headers));
    headers.remove(CONTENT_LENGTH);
    assert!(!body_refusal_headers(gateway, initial, status, &headers));
}

const STALE_REVISION: &str = "session revision changed; reopen to sync the original chat";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rejection {
    BeforeWork,
    SyncRequired,
}

// Inspect the actual terminal frame, not an error chain that may quote one.
// In particular, a generic 409 can be a tool with an unknown outcome.
fn rejection(
    status: StatusCode,
    body: &str,
    observed: bool,
    native_vault: bool,
) -> Option<Rejection> {
    use jcode_provider_core::recovery::{HOSTED_ACCOUNT_COOLDOWN, HOSTED_POOL_UNAVAILABLE};
    if !status.is_client_error()
        || observed
        || body.trim().is_empty()
        || crate::network_retry::hosted_turn_stop(body).is_some()
    {
        return None;
    }
    match status.as_u16() {
        400 | 401 | 402 | 403 | 404 | 413 | 422 | 429 => Some(Rejection::BeforeWork),
        409 if routing_consent::from_response(body).is_some() => Some(Rejection::BeforeWork),
        // Current gateways translate the two pre-inference vault refusals
        // below into /account guidance. Only an exact native terminal can
        // retire the pending witness. Never match an upstream login error.
        409 if native_vault
            && matches!(
                body.strip_prefix("turn execution or persistence failed: "),
                Some(HOSTED_ACCOUNT_COOLDOWN | HOSTED_POOL_UNAVAILABLE)
            ) =>
        {
            Some(Rejection::BeforeWork)
        }
        409 => match body.trim() {
            STALE_REVISION
            | "session already has an active turn"
            | "session already owned or unavailable"
            | "invalid or unavailable handoff" => Some(Rejection::SyncRequired),
            "turn execution or persistence failed: selected serverless account is not in the uploaded vault"
            | "turn execution or persistence failed: selected serverless account is cooling down"
            | "turn execution or persistence failed: AuthProxy routing revision changed during account selection"
            | "turn execution or persistence failed: Jcode could not refresh the selected serverless login. Check /login or choose another account with /model."
            | "turn execution or persistence failed: exact route account unavailable"
            | "turn execution or persistence failed: no BYOK pool account currently available" => {
                Some(Rejection::BeforeWork)
            }
            _ => None,
        },
        _ => None,
    }
}

#[test]
fn only_explicit_pre_work_refusals_can_retire_the_pending_identity() {
    for body in [STALE_REVISION, "session already has an active turn"] {
        assert_eq!(
            rejection(StatusCode::CONFLICT, body, false, false),
            Some(Rejection::SyncRequired)
        );
        assert_eq!(rejection(StatusCode::CONFLICT, body, true, false), None);
    }
    let consent = jcode_provider_core::ProviderFailoverPrompt {
        from_provider: "anthropic".into(),
        from_label: "Work".into(),
        to_provider: "openai".into(),
        to_label: "Backup".into(),
        target_route: None,
        reason: "quota".into(),
        estimated_input_chars: 10,
        estimated_input_tokens: 3,
    }
    .to_error_message();
    assert_eq!(
        rejection(StatusCode::CONFLICT, &consent, false, false),
        Some(Rejection::BeforeWork)
    );
    assert_eq!(rejection(StatusCode::CONFLICT, &consent, true, false), None);
    for (status, body) in [
        (StatusCode::CONFLICT, "session state unavailable"),
        (
            StatusCode::CONFLICT,
            "turn execution or persistence failed: hosted turn not replayable: selected serverless account is cooling down",
        ),
        (
            StatusCode::TOO_MANY_REQUESTS,
            "hosted turn outcome unknown: quota",
        ),
        (StatusCode::BAD_GATEWAY, "failed"),
        (StatusCode::BAD_REQUEST, ""),
    ] {
        assert_eq!(rejection(status, body, false, false), None);
    }
}

impl Submission<'_> {
    async fn prepare_upload_retry(&self) -> Result<preflight::Prepared> {
        use crate::message::ConnectionPhase;
        use crate::network_retry::{NetworkChanges, SERVERLESS_UPLOAD_EXHAUSTED};
        let native = self.native.context(continuity::UNVERIFIED)?;
        let input = native.local_input.context(continuity::UNVERIFIED)?;
        // A separately dispatched interleave has its own delivery contract.
        anyhow::ensure!(
            native.interleaves.is_none_or(|fwd| fwd
                .sent
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()),
            continuity::UNVERIFIED
        );
        let reconnect = async {
            native
                .progress
                .send(Progress::Connection(
                    ConnectionPhase::Connecting,
                    "Upload timed out before work started. Reconnecting for one retry…",
                ))
                .await?;
            NetworkChanges::new().wait(Duration::from_secs(2)).await;
            self.check_cancelled()?;
            input.validate(self.session_id, self.gateway_url, self.grant)?;
            let ready = native
                .prepare(self.gateway_url, self.session_id, self.grant, &self.request)
                .await?;
            anyhow::ensure!(
                ready.continuity
                    && ready.grant == self.grant
                    && !ready.device_offline
                    && ready.progress == self.progress_mode,
                SERVERLESS_UPLOAD_EXHAUSTED
            );
            Ok(ready)
        };
        tokio::select! {
            biased;
            _ = self.cancel.stopped() => anyhow::bail!(jcode_provider_core::recovery::CANCELLED),
            result = reconnect => result,
        }
    }

    fn check_cancelled(&self) -> Result<()> {
        anyhow::ensure!(
            !self.cancel.cancelled()
                && !crate::turn_cancel_registry::active_turn_signals(self.session_id)
                    .iter()
                    .any(|signal| signal.is_set()),
            "turn cancelled before remote submission"
        );
        Ok(())
    }

    async fn attempt(
        &self,
        resume: Option<&str>,
        prepared: Option<&preflight::Prepared>,
        reverify: Option<sandbox::Enrollment>,
    ) -> Result<TurnOutcome> {
        self.check_cancelled()?;
        let initial = self.native.filter(|_| resume.is_none());
        // A replacement generation may silently ignore a restriction that
        // the original gateway understood. Never send it the continuation.
        let scoped = self.request.tool_scope().is_some();
        if resume.is_some() && scoped {
            // The initial preflight error can say nothing was sent. Do not
            // chain that advice after a gateway has already run the turn.
            conversation::require_context_support(
                self.gateway_url,
                self.request.context.as_ref(),
                self.request.provider == "worker",
            )
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "hosted turn outcome unknown: could not verify tool restrictions on the replacement gateway. \
                     Tools may already have run. Review your workspace and check the runtime version before continuing."
                )
            })?;
        }
        let enrollment = if let Some(original) = reverify {
            let lifecycle = self
                .native
                .and_then(|n| n.grant_lifecycle)
                .context("hosted turn outcome unknown: workspace login unavailable")?;
            let current = lifecycle
                .sandbox_enrollment(self.gateway_url, self.session_id, self.grant, &self.request)
                .await;
            Some(current.filter(|now| resume.is_some() && now.same_login(original))
                .context("hosted turn outcome unknown: workspace authorization changed. Review the original chat before continuing.")?)
        } else {
            prepared.and_then(|p| p.sandbox)
        };
        let mut offline = prepared.is_some_and(|p| p.device_offline);
        if let Some(native) = initial {
            // Health checks and vault repair can outlive the worker attached
            // by complete(). Only reconnect before delivery, to the same workspace.
            let worker = native.execution;
            anyhow::ensure!(
                worker.generation() == native.generation,
                "execution workspace changed before turn submission"
            );
            if !offline {
                offline = preflight::device_error(
                    worker.ensure_ready(self.gateway_url, self.grant).await,
                    self.session_id,
                    &self.request,
                    enrollment.is_some(),
                )?
                .is_some();
            }
            anyhow::ensure!(
                worker.generation() == native.generation,
                "execution workspace changed before turn submission"
            );
            self.check_cancelled()?;
        }
        let kind = if reverify.is_some() {
            PostKind::WorkspaceResume
        } else if resume.is_some() {
            PostKind::Resume
        } else if offline {
            PostKind::WithoutDevice
        } else {
            PostKind::Initial
        };
        let input = initial.and_then(|native| native.local_input);
        let (client, post, url) = turn_post(
            self.gateway_url,
            self.session_id,
            kind,
            scoped,
            prepared.map(|p| &p.client),
            input,
            || enrollment?.authorization(self.native?.grant_lifecycle?),
        )?;
        let mut post = post
            .header(jcode_serverless::gateway::TURN_ID_HEADER, self.turn_id)
            .header(
                jcode_serverless::gateway::upgrade::HEADER,
                jcode_serverless::gateway::upgrade::PROTOCOL.to_string(),
            )
            .header("x-jcode-client-os", std::env::consts::OS)
            .header("x-jcode-client-version", client_version_header())
            .header(jcode_serverless::gateway::STREAM_TURN_HEADER, "1")
            .header(jcode_form_wire::TURN_HEADER, jcode_form_wire::TURN_OFFER)
            .header(SERVING_MODEL_HEADER, "1")
            .header(RESPONSE_USAGE_HEADER, "1")
            .header(SESSION_API_COST_HEADER, "1")
            .header(GRANT_HEADER, self.grant);
        if self.native.is_some() {
            post = post.header("x-jcode-handoff", "v1");
        }
        if let Some(token) = resume {
            post = post.header("x-jcode-resume", token);
        } else if let Some(previous) = self.supersede_stale {
            // Older gateways only honor "1", so this also fails safe there.
            post = post.header(
                jcode_serverless::gateway::SUPERSEDE_STALE_TURN_HEADER,
                previous.to_string(),
            );
        }
        self.check_cancelled()?;
        anyhow::ensure!(
            self.native
                .is_none_or(|native| native.execution.generation() == native.generation),
            "execution workspace changed before turn submission"
        );
        let _pending_body;
        if let Some(input) = input {
            // Worker attachment can outlive a session or cursor change.
            input.validate(self.session_id, self.gateway_url, self.grant)?;
            (post, _pending_body) = input.submit(post, self.turn_id, &self.request)?;
        } else {
            post = post.json(&self.request);
        }
        // Interleaves must outlive the POST headers, including the SSE body.
        let response = self.receive(&client, post, &url, kind);
        tokio::pin!(response);
        if let Some(fwd) = self.native.and_then(|turn| turn.interleaves) {
            tokio::select! {
                result = &mut response => result,
                _ = fwd.run(&client, self.gateway_url, self.session_id, self.grant, self.turn_id) => response.await,
            }
        } else {
            response.await
        }
    }

    async fn receive(
        &self,
        client: &reqwest::Client,
        post: reqwest::RequestBuilder,
        url: &str,
        kind: PostKind,
    ) -> Result<TurnOutcome> {
        let resumed = kind.resumed();
        // Capture the original device before sending. A sandbox-only turn
        // never acquires a worker merely because it has a live stream.
        let mut repair = if kind == PostKind::WithoutDevice {
            None
        } else {
            self.worker_repair()
        };
        let progress = self.native.map(|turn| turn.progress);
        let local = self.native.and_then(|n| n.local_input).filter(|_| !resumed);
        // A receipt is issued only after a completed tool round. Its work
        // predates this leg's progress frames and must not be replayed.
        let mut observed = resumed;
        let sent = std::time::Instant::now();
        let send = post.send();
        tokio::pin!(send);
        // Streaming gateways send headers before executing the turn. Don't
        // open a competing connection just to abandon it as headers arrive.
        let resp = if let Some(progress) = progress
            && self.progress_mode == conversation::ProgressMode::LegacyPoll
        {
            let poll = poll_turn_progress(
                client,
                self.gateway_url,
                self.session_id,
                self.grant,
                self.turn_id,
                progress,
                &mut observed,
            );
            tokio::select! {
                resp = &mut send => resp,
                _ = poll => send.await,
            }
        } else {
            send.await
        };
        let resp = match resp {
            Ok(resp) => resp,
            Err(error) if !observed && (error.is_connect() || error.is_builder()) => {
                // The pending body guard handles a pre-delivery failure.
                return Err(
                    anyhow::Error::new(error).context(format!("failed to connect to {url}"))
                );
            }
            // The body may have been delivered before the network dropped.
            // Ask for the original turn's result (a read-only GET that waits
            // for connectivity) instead of failing or replaying the prompt.
            Err(error) if self.revision_supported && error.status().is_none() => {
                crate::logging::warn(&format!(
                    "Hosted submission response lost ({error}); checking the original turn"
                ));
                return self
                    .lookup_result(client, progress, repair, ProgressOffset::default())
                    .await;
            }
            Err(error) => {
                return Err(anyhow::Error::new(error)
                    .context("hosted turn outcome unknown: lost submission response"));
            }
        };
        let status = resp.status();
        crate::logging::event_info(
            "HOSTED_TURN_HEADERS",
            [
                ("session", self.session_id.to_owned()),
                ("resume", resumed.to_string()),
                ("status", status.as_u16().to_string()),
                ("elapsed_ms", sent.elapsed().as_millis().to_string()),
            ],
        );
        let upgrade_refusal = status == StatusCode::UPGRADE_REQUIRED && resp.url().as_str() == url;
        let body_refusal = self.revision_supported
            && local.is_some()
            && jcode_serverless::gateway::valid_session_id(self.session_id)
            && resp.url().as_str() == url
            && body_refusal_headers(self.gateway_url, kind, status, resp.headers());
        let format = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| match value.to_str() {
                Ok(mime) => jcode_form_wire::Format::response(mime, true),
                Err(_) => None,
            })
            .filter(|_| status == StatusCode::OK);
        let (status, body) = if let Some(format) = format {
            // A follow-up can arrive as soon as the final frame is shown.
            // Prepare only the next independent transports during this body.
            // These headers say nothing about the outcome of the current turn.
            if !resumed
                && resp.url().as_str() == url
                && let Some(native) = self.native
                && native.generation == native.execution.generation()
            {
                native.execution.warmup.replenish(
                    self.gateway_url,
                    native.grant_lifecycle,
                    &self.request.provider,
                );
            }
            let can_lookup = resp
                .headers()
                .get("x-jcode-turn-result")
                .is_some_and(|v| v == "v1");
            let body = resp
                .bytes_stream()
                .map_err(io::Error::other)
                .into_async_read();
            let mut offset = ProgressOffset::default();
            let events = read_turn_events(
                body,
                progress,
                &mut observed,
                &mut offset,
                self.sync_missing_route(),
                can_lookup,
                format,
            );
            // The stream is authoritative. Dropping the watcher also cancels
            // any in-progress check or upgrade before a handoff or lookup.
            let result = if let Some(watcher) = &mut repair {
                let watch = watcher.watch(self, client);
                tokio::pin!(events, watch);
                let mut watching = true;
                loop {
                    tokio::select! {
                        biased;
                        _ = self.cancel.stopped() => anyhow::bail!(jcode_provider_core::recovery::CANCELLED),
                        end = &mut events => break end,
                        _ = &mut watch, if watching => watching = false,
                    }
                }
            } else {
                events.await
            };
            // A read-only probe can overtake SSE frames. Never relay its
            // contents twice or mistake a late rejection for pre-work failure.
            observed |= repair.as_ref().is_some_and(|r| r.observed_work);
            match result {
                Ok(end) => end,
                Err(error) if can_lookup && error.is::<std::io::Error>() => {
                    return self.lookup_result(client, progress, repair, offset).await;
                }
                Err(error) => return Err(error),
            }
        } else {
            // An incomplete error body is no more conclusive than an incomplete
            // success. reqwest's text() also silently replaces invalid UTF-8.
            let bytes = resp
                .bytes()
                .await
                .context("hosted turn outcome unknown: unreadable turn response")?;
            let body = std::str::from_utf8(&bytes)
                .context("hosted turn outcome unknown: invalid turn response encoding")?;
            if upgrade_refusal && let Some(runtime) = upgrade::refusal(body) {
                // Only the direct initial POST is pre-work. A failed resume
                // still owns its original pending ID, even with a valid 426.
                if !observed && let Some(input) = local {
                    anyhow::ensure!(input.rejected(self.turn_id, false), continuity::UNVERIFIED);
                }
                let detail = upgrade::guidance(self.gateway_url, &runtime).await;
                if observed {
                    anyhow::bail!(
                        "hosted turn outcome unknown: {detail} Your message was not resent."
                    );
                }
                anyhow::bail!(
                    "{detail} The turn was refused before execution. Your message was not resent."
                );
            }
            if confirmed_body_refusal(body_refusal, observed, body)
                && let Some(input) = local
            {
                // Even a concurrent Stop must not leave a proven refusal pending.
                anyhow::ensure!(input.rejected(self.turn_id, false), continuity::UNVERIFIED);
                self.check_cancelled()?;
                return Ok(TurnOutcome::UploadRefused);
            }
            (status, body.to_owned())
        };
        let native_vault = format.is_some()
            && self.revision_supported
            && kind == PostKind::Initial
            && local.is_some()
            && matches!(self.request.provider.as_str(), "openai" | "anthropic")
            && self.request.context.as_ref().is_some_and(|ctx| {
                ctx.inference_binding.is_none()
                    && !ctx.worker_owns_loop
                    && !ctx.worker_handles_tools
            });
        let refused = rejection(status, &body, observed, native_vault);
        if let Some(input) = local
            && let Some(kind) = refused
        {
            input.rejected(self.turn_id, kind == Rejection::SyncRequired);
        }
        if self.revision_supported
            && status == StatusCode::CONFLICT
            && body
                .strip_prefix("turn execution or persistence failed: ")
                .is_some_and(|error| {
                    error.starts_with(jcode_provider_core::recovery::HOSTED_UNKNOWN)
                })
        {
            self.confirm_terminal_loss().await?;
        }
        if status == StatusCode::CONFLICT && body.trim() == STALE_REVISION {
            anyhow::bail!(
                "hosted turn outcome unknown: {STALE_REVISION}. Your message was not resent."
            );
        }
        let result = finish(&self.request, status, body, observed);
        if local.is_some() && refused.is_none() {
            return result
                .map_err(|error| prevent_replay(error, "could not confirm original turn"));
        }
        result
    }

    async fn sync_missing_route(&self) {
        let Some(context) = self.request.context.as_ref() else {
            return;
        };
        let Some(native) = self.native else { return };
        let provider = self.request.provider.as_str();
        if context.inference_binding.is_some()
            || !matches!(provider, "openai" | "anthropic")
            || !context
                .route
                .as_ref()
                .and_then(|r| r.api_method.as_deref())
                .is_some_and(|method| {
                    jcode_provider_core::oauth_account_label(method).is_some()
                        && native
                            .grant_lifecycle
                            .map_or_else(
                                ServerlessGatewayProvider::vault_provider_keys,
                                |lifecycle| lifecycle.vault_keys(),
                            )
                            .iter()
                            .any(|key| {
                                ServerlessGatewayProvider::pool_key_to_api_method(key) == method
                            })
                })
            || native.execution.generation() != native.generation
            || self.check_cancelled().is_err()
            || self.vault_sync.set(()).is_err()
        {
            return;
        }
        let repair = reupload_local_vault(
            self.gateway_url,
            provider,
            self.grant,
            Some(context),
            native.grant_lifecycle,
        );
        tokio::select! {
            biased;
            _ = self.cancel.stopped() => {}
            result = tokio::time::timeout(Duration::from_secs(10), repair) => {
                if !matches!(result, Ok(Ok(()))) {
                    crate::logging::warn("Could not sync the current serverless account. Waiting for the original turn result.");
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "handoff_tests.rs"]
mod tests;
