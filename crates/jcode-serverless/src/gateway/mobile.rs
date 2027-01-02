//! Non-network Cloud session operations. A verified grant identifies a tenant
//! and a default provider. Only `prepare_turn` constructs an executor request.

pub(super) mod history;
mod store;
#[cfg(target_os = "linux")]
pub(super) use store::remote_clock;
#[cfg(test)]
mod tests;

use super::{TurnContext, TurnRequest, TurnRoute, cancellation::TurnCancellations};
use crate::TenantContext;
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use jcode_harness_api::{
    API_VERSION_MAJOR, ApiEvent, ApiRequest, ErrorCode, ModelRouteInfo, RuntimeCommand,
};
use jcode_message_types::Message;
use serde_json::Value;
use store::Settings;

/// Missing from this tenant (including a stale or cross-tenant restore).
/// Distinguish that terminal outcome from a temporary storage failure.
#[derive(Debug)]
pub(super) struct UnknownSession;

impl std::fmt::Display for UnknownSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cloud session not found.")
    }
}

impl std::error::Error for UnknownSession {}

fn check_provider(provider: &str) -> Result<()> {
    ensure!(
        matches!(provider, "anthropic" | "openai"),
        "Invalid Cloud provider"
    );
    Ok(())
}

// This is a guest path, never a directory to resolve on the gateway host.
fn check_dir(dir: Option<&str>) -> Result<()> {
    if let Some(dir) = dir {
        ensure!(
            dir.len() <= 4096
                && !dir.contains('\\')
                && !dir.chars().any(char::is_control)
                && (dir == "/home/jcode"
                    || dir.strip_prefix("/home/jcode/").is_some_and(|suffix| {
                        suffix
                            .split('/')
                            .all(|part| !matches!(part, "" | "." | "..") && part.len() <= 255)
                    })),
            "Choose a directory under /home/jcode"
        );
    }
    Ok(())
}

// Only SetModel writes a pin. Reporting the default must not disable automatic
// plan fallback or turn an expected model into a receipt for a served turn.
fn effective_model(settings: &Settings) -> Option<String> {
    settings.model.clone().or_else(|| {
        let model = super::byok_default_model(&settings.provider);
        super::valid_served_model(&model).then_some(model)
    })
}

fn supported_effort(settings: &Settings, effort: &str) -> bool {
    // "swarm" is a UI sentinel, never a provider value.
    effort != "swarm"
        && jcode_provider_core::inferred_reasoning_efforts(
            Some(&settings.provider),
            effective_model(settings).as_deref(),
        )
        .contains(&effort)
}

fn route_spec(route: &ModelRouteInfo) -> Option<String> {
    let provider = route.api_method.strip_prefix("serverless:")?;
    (check_provider(provider).is_ok() && route.available && !route.model.is_empty())
        .then(|| format!("{provider}:{}", route.model))
}

fn reply(provider: &str, event: ApiEvent, active_turn_id: Option<String>) -> Result<Value> {
    #[derive(serde::Serialize)]
    struct Reply<'a> {
        provider: &'a str,
        event: ApiEvent,
        #[serde(skip_serializing_if = "Option::is_none")]
        active_turn_id: Option<String>,
    }
    serde_json::to_value(Reply {
        provider,
        event,
        active_turn_id: active_turn_id.filter(|id| !id.is_empty()),
    })
    .map_err(|_| anyhow!("Cloud reply unavailable"))
}

pub(super) fn request(
    ctx: &TenantContext,
    provider: &str,
    input: ApiRequest,
    active: &TurnCancellations,
    routes: Vec<ModelRouteInfo>,
) -> Result<Value> {
    use ApiRequest as A;
    ensure!(!ctx.tenant_id().is_local(), "Hosted tenant required");
    check_provider(provider)?;
    // The HTTP dispatcher deliberately doesn't discover routes for Info.
    // Passive refresh must not acquire a device, consult the vault or send a turn.
    let (input, routes) = match input {
        A::RuntimeCommand {
            session_id,
            command: RuntimeCommand::Info,
            args,
        } if args.is_empty() => (A::GetRuntimeInfo { session_id }, vec![]),
        other => (other, routes),
    };
    let plain = |event| reply(provider, event, None);
    let id = match &input {
        A::Hello {
            min_version,
            max_version,
            ..
        } => {
            if !(*min_version..=*max_version).contains(&API_VERSION_MAJOR) {
                return plain(ApiEvent::Error {
                    code: ErrorCode::UnsupportedVersion,
                    message: "Unsupported Cloud API version".into(),
                });
            }
            return plain(ApiEvent::HelloOk {
                version: API_VERSION_MAJOR,
                server: concat!("jcode-serverless/", env!("CARGO_PKG_VERSION")).into(),
                capabilities: vec![],
            });
        }
        A::Ping => return plain(ApiEvent::Pong),
        A::CreateSession {
            working_dir,
            system_prompt,
            tool_allowlist,
            read_only,
        } => {
            ensure!(
                system_prompt.is_none() && tool_allowlist.is_none() && !read_only,
                "Unsupported Cloud session options"
            );
            check_dir(working_dir.as_deref())?;
            let mut created = plain(ApiEvent::Attached {
                session: Settings::new(provider, working_dir.clone()).create(ctx, None)?,
            })?;
            created["execution_environments"] = serde_json::json!([]);
            return Ok(created);
        }
        A::ListSessions { limit, .. } => {
            return plain(ApiEvent::Sessions {
                sessions: store::list(ctx, active, *limit)?,
            });
        }
        A::AttachSession { session_id }
        | A::GetHistory { session_id }
        | A::PeekSession { session_id, .. }
        | A::ForkSession { session_id }
        | A::GetRuntimeInfo { session_id }
        | A::ListModels { session_id }
        | A::SetModel { session_id, .. }
        | A::SetReasoningEffort { session_id, .. }
        | A::RenameSession { session_id, .. }
        | A::Clear { session_id }
        | A::Compact { session_id }
        | A::RuntimeCommand {
            session_id,
            command: RuntimeCommand::Usage,
            ..
        } => session_id.clone(),
        _ => bail!("Unsupported Cloud request"),
    };
    let _lock = matches!(
        input,
        A::SetModel { .. }
            | A::SetReasoningEffort { .. }
            | A::RenameSession { .. }
            | A::Clear { .. }
    )
    .then(|| Settings::lock(ctx))
    .transpose()?;
    let mut settings = if matches!(input, A::AttachSession { .. }) {
        Settings::attach(ctx, &id, provider)?
    } else {
        Settings::load(ctx, &id, provider)?
    };
    let clock = if matches!(input, A::AttachSession { .. } | A::GetHistory { .. }) {
        store::active_clock(ctx.store(), active, &id)?
    } else {
        None
    };
    let remote = clock.as_ref().is_some_and(|(turn, _)| {
        active
            .live_progress(ctx.tenant_id().as_key(), &id, turn)
            .is_none()
    });
    let (active_id, start) = clock.map_or((None, None), |(id, start)| (Some(id), start));
    let environment_id = matches!(
        input,
        A::AttachSession { .. } | A::GetHistory { .. } | A::GetRuntimeInfo { .. } | A::Clear { .. }
    )
    .then(|| id.clone());
    let event = match input {
        A::AttachSession { .. } => ApiEvent::Attached {
            session: settings.info(ctx, &id, active_id.is_some())?,
        },
        A::GetHistory { .. } | A::PeekSession { .. } => {
            let limit = match input {
                A::PeekSession { limit, .. } => limit.unwrap_or(12).min(100) as usize,
                _ => 4096,
            };
            history::event(id.clone(), store::transcript(ctx, &id)?, limit)
        }
        A::ForkSession { .. } => ApiEvent::SessionForked {
            session: settings.create(ctx, Some(&id))?,
        },
        A::GetRuntimeInfo { .. } => ApiEvent::RuntimeInfo {
            session_id: id,
            provider: Some("serverless".into()),
            model: effective_model(&settings),
            reasoning_effort: settings.reasoning_effort,
            auth_method: None,
            account_label: None,
            routes,
        },
        A::ListModels { .. } => ApiEvent::Models {
            session_id: id,
            models: routes.iter().filter_map(route_spec).collect(),
            current: effective_model(&settings),
        },
        A::SetModel { model, .. } => {
            // Only the server-discovered Cloud default account can be selected.
            ensure!(
                routes
                    .iter()
                    .filter_map(route_spec)
                    .any(|spec| spec == model),
                "Cloud model unavailable"
            );
            let (next, name) = model.split_once(':').context("Invalid Cloud model")?;
            settings.provider = next.into();
            settings.model = Some(name.into());
            if settings
                .reasoning_effort
                .as_ref()
                .is_some_and(|e| !supported_effort(&settings, e))
            {
                settings.reasoning_effort = None;
            }
            settings.save(ctx, &id)?;
            ApiEvent::Ok
        }
        A::SetReasoningEffort { effort, .. } => {
            ensure!(
                supported_effort(&settings, &effort),
                "Unsupported reasoning effort"
            );
            settings.reasoning_effort = Some(effort);
            settings.save(ctx, &id)?;
            ApiEvent::Ok
        }
        A::RenameSession { title, .. } => {
            let title = title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned);
            ensure!(
                title
                    .as_ref()
                    .is_none_or(|t| t.len() <= 512 && !t.chars().any(char::is_control)),
                "Invalid Cloud session title"
            );
            settings.title = title.clone();
            let display_title = settings
                .info(ctx, &id, false)?
                .title
                .unwrap_or_else(|| "New chat".into());
            settings.save(ctx, &id)?;
            ApiEvent::SessionRenamed {
                session_id: id,
                title,
                display_title,
            }
        }
        A::Clear { .. } => {
            settings.clear(ctx, &id, active)?;
            ApiEvent::Ok
        }
        A::Compact { .. } | A::RuntimeCommand { .. } => ApiEvent::Error {
            code: ErrorCode::UnknownRequest,
            message: "This command is not supported in Cloud sessions.".into(),
        },
        _ => bail!("Unsupported Cloud request"),
    };
    let mut output = reply(&settings.provider, event, active_id)?;
    if let Some(ms) = start {
        output["active_turn_started_at_ms"] = ms.into();
    }
    // The owner reports live presence and usage through /result. This
    // generation's device registry would incorrectly paint it offline.
    if let Some(id) = environment_id
        && !remote
    {
        output["execution_environments"] =
            serde_json::json!(super::environments::mobile_snapshot(ctx, &id));
        super::session_cost::mobile_snapshot(
            ctx,
            &id,
            active,
            &settings.provider,
            settings.model.as_deref(),
            &mut output,
        );
    }
    Ok(output)
}

// Match the mobile photo/video envelope, including standard (not URL) base64.
pub(super) fn valid_media(kind: &str, data: &str) -> bool {
    let max: usize = match kind {
        "image/png" | "image/jpeg" | "image/webp" | "image/gif" => 12 * 1024 * 1024,
        "video/mp4" | "video/quicktime" | "video/webm" => 16 * 1024 * 1024,
        _ => return false,
    };
    if data.is_empty() || data.len() > max.div_ceil(3) * 4 {
        return false;
    }
    let Ok(bytes) = STANDARD.decode(data) else {
        return false;
    };
    if bytes.len() > max {
        return false;
    }
    match kind {
        "video/mp4" | "video/quicktime" => matches!(
            bytes.get(4..8),
            Some(b"ftyp" | b"moov" | b"wide" | b"mdat" | b"free")
        ),
        "video/webm" => bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]),
        _ => true,
    }
}

pub(super) fn turn_context() -> TurnContext {
    TurnContext {
        tool_scope: None,
        jarvis: None,
        feedback_enabled: false,
        supports_inline_html: false,
        inference_binding: None,
        worker_owns_loop: false,
        worker_handles_tools: false,
        submitting_client_env: None,
        route: None,
        account_quota: Default::default(),
        allow_account_failover: false,
        allow_model_fallback: None,
        retry_recoverable_rate_limits: false,
        reasoning_effort: None,
        history: Vec::new(),
        system: None,
        current_message: None,
    }
}

pub(super) fn prepare_turn(
    ctx: &TenantContext,
    provider: &str,
    input: ApiRequest,
) -> Result<(String, TurnRequest, Option<String>)> {
    ensure!(!ctx.tenant_id().is_local(), "Hosted tenant required");
    check_provider(provider)?;
    let ApiRequest::SendMessage {
        session_id,
        content,
        images,
        system_reminder: None,
        no_reply: false,
    } = input
    else {
        bail!("Expected a Cloud user message");
    };
    ensure!(
        !content.trim().is_empty() || !images.is_empty(),
        "Empty Cloud message"
    );
    ensure!(
        images.len() <= 16
            && images.iter().map(|(_, data)| data.len()).sum::<usize>() + content.len()
                <= super::MAX_BODY_BYTES,
        "Cloud message too large"
    );
    let settings = Settings::load(ctx, &session_id, provider)?;
    ensure!(
        settings.provider == provider,
        "Cloud model changed, reconnect before sending"
    );
    ensure!(
        images.iter().all(|(mime, data)| valid_media(mime, data)),
        "Unsupported or invalid Cloud attachment"
    );
    let message = Message::user_with_images(&content, images);
    // No context from the client or a prior executor. The gateway fills history
    // from the committed transcript *after* it takes the session lease.
    let context = TurnContext {
        current_message: Some(
            serde_json::to_value(message).map_err(|_| anyhow!("Invalid Cloud message"))?,
        ),
        allow_account_failover: true,
        allow_model_fallback: Some(settings.model.is_none()),
        route: settings.model.map(|model| TurnRoute {
            model,
            api_method: None,
        }),
        reasoning_effort: settings.reasoning_effort,
        ..turn_context()
    };
    let request = TurnRequest {
        plan_title: None,
        prompt: content,
        provider: provider.into(),
        context: Some(context),
    };
    Ok((session_id, request, settings.working_dir))
}
