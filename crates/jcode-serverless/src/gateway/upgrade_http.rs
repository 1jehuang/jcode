//! Operator-controlled rolls and the admission fence for new work. No client
//! can change a drain target. Keep result, interleave and Stop routes available.
use super::*;

pub(super) fn turn_route(path: &str) -> Option<(&str, &str)> {
    path.strip_prefix("/v1/sessions/")
        .and_then(|rest| rest.rsplit_once('/'))
        .filter(|(_, action)| {
            matches!(
                *action,
                "turn"
                    | "resume"
                    | "scoped-turn"
                    | "scoped-resume"
                    | "workspace-resume"
                    | "scoped-workspace-resume"
            )
        })
}

pub(super) fn control_path(path: &str) -> bool {
    matches!(
        path,
        "/v1/admin/drain" | "/v1/admin/undrain" | "/v1/admin/error-resolution" | "/v1/admin/reload"
    )
}

pub(super) async fn control(
    mut stream: TcpStream,
    path: &str,
    body: Vec<u8>,
    handlers: GatewayHandlers,
    admin_token_hdr: Option<String>,
    metrics: Arc<StdMutex<GatewayMetrics>>,
    storage_root: PathBuf,
) -> Result<()> {
    if path != "/v1/admin/reload" {
        if !handlers.admin_token.as_ref().is_some_and(|expected| {
            !expected.expose().is_empty()
                && admin_token_hdr
                    .as_ref()
                    .is_some_and(|p| ct_eq(p.as_bytes(), expected.expose().as_bytes()))
        }) {
            return respond(
                &mut stream,
                "403 Forbidden",
                "text/plain",
                b"admin token required",
            )
            .await;
        }
        if path == "/v1/admin/error-resolution" {
            return session_usage::resolutions::serve(&mut stream, storage_root, &body).await;
        }
        let draining = path == "/v1/admin/drain";
        let Ok(target) = upgrade::drain_target(draining, &body) else {
            return respond(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                b"invalid upgrade target",
            )
            .await;
        };
        metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .change_route(draining, target.clone());
        let mut state = serde_json::json!({"draining":draining});
        if let Some(target) = target {
            state["target"] = serde_json::to_value(target)?;
        }
        let body = state.to_string();
        return respond(&mut stream, "200 OK", "application/json", body.as_bytes()).await;
    }
    if let Some(expected) = &handlers.admin_token {
        match admin_token_hdr {
            None => {
                return respond(
                    &mut stream,
                    "401 Unauthorized",
                    "text/plain",
                    b"missing admin token",
                )
                .await;
            }
            Some(ref provided) if !ct_eq(provided.as_bytes(), expected.expose().as_bytes()) => {
                return respond(
                    &mut stream,
                    "403 Forbidden",
                    "text/plain",
                    b"invalid admin token",
                )
                .await;
            }
            Some(_) => {}
        }
    }
    let req: ReloadRequest = if body.is_empty() {
        ReloadRequest {
            release_tag: None,
            download_url: None,
        }
    } else {
        let Ok(parsed) = serde_json::from_slice(&body) else {
            return respond(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                b"invalid reload json",
            )
            .await;
        };
        parsed
    };
    let Some(handler) = handlers.reload_handler else {
        return respond(
            &mut stream,
            "501 Not Implemented",
            "text/plain",
            b"reload handler not configured",
        )
        .await;
    };
    match handler(req).await {
        Ok(detail) => {
            let out = serde_json::json!({ "reloading": true, "detail": detail }).to_string();
            return respond(
                &mut stream,
                "202 Accepted",
                "application/json",
                out.as_bytes(),
            )
            .await;
        }
        Err(err) => {
            let msg = format!("reload failed: {err}");
            return respond(
                &mut stream,
                "500 Internal Server Error",
                "text/plain",
                msg.as_bytes(),
            )
            .await;
        }
    }
}

pub(super) fn refusal(
    method: &str,
    path: &str,
    turn: bool,
    migration: &handoff::Headers,
) -> Option<String> {
    // Health can race cutover. Only gate new execution requests, never Stop,
    // receipt lookup, interleave or other controls for an existing owner.
    if method == "POST"
        && (turn
            || matches!(
                path,
                "/v1/mobile/turn"
                    | "/v1/mobile/resume"
                    | "/v1/mobile/native-turn"
                    | continuity::inbox::PATH
            ))
    {
        let offered = migration.protocol.unwrap_or(1);
        let runtime = upgrade::Runtime::current();
        if !runtime.accepts(offered) {
            let error = serde_json::json!({"error":"client_upgrade_required", "message":runtime.instruction(offered),"runtime":runtime});
            return Some(error.to_string());
        }
    }
    None
}
