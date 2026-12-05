//! Remote effort and runtime commands.

use super::*;

pub(super) async fn apply_remote_effort_direction(
    app: &mut App,
    remote: &mut RemoteConnection,
    direction: i8,
) -> Result<()> {
    // Use the best-known provider/model identity (server-reported when
    // available, header hints during the pre-History bootstrap window) and
    // live remote catalog routes so effort cycling works immediately after
    // spawn and reflects discovered sibling models (e.g. Antigravity).
    let efforts = app.remote_available_efforts();
    let current = app.remote_reasoning_effort_hint();
    let current = current.as_deref();
    let Some(next_index) = app_mod::helpers::cycled_effort_index(&efforts, current, direction)
    else {
        app.set_status_notice("Reasoning effort not available for this provider");
        return Ok(());
    };
    let next_effort = efforts[next_index];
    if Some(next_effort) == current {
        let label = app_mod::effort_display_label(next_effort);
        app.set_status_notice(format!(
            "Effort: {} (already at {})",
            label,
            if direction > 0 { "max" } else { "min" }
        ));
    } else {
        request_remote_effort(app, remote, next_effort).await?;
    }
    Ok(())
}

/// Canonical runtime commands never run the similarly named laptop handler.
/// Keep argument validation and destructive-action confirmation on the daemon.
pub(super) fn ssh_runtime_command(input: &str) -> Option<(&'static str, Vec<String>)> {
    if let Some(command) = super::super::ssh_host::command(input) {
        return Some(command);
    }
    let mut words = input.split_whitespace();
    let token = words.next()?;
    let command = match token {
        "/poke" => "poke",
        "/improve" => "improve",
        "/refactor" => "refactor",
        "/fix" => "fix",
        "/skills" => "skills",
        "/refresh-model-list" => "refresh_model_list",
        "/context" => "context",
        "/info" => "info",
        "/cache" => "cache",
        "/agents" => "agents",
        "/subagent-model" => "subagent_model",
        "/autoreview" => "autoreview",
        "/autojudge" => "autojudge",
        "/review" => "review",
        "/judge" => "judge",
        "/subagent" => "subagent",
        "/telemetry" => "telemetry",
        "/subscription" => "subscription",
        "/overnight" => "overnight",
        "/productivity" | "/wrapped" => "productivity",
        "/initiatives" | "/goals" => "initiatives",
        "/auth" => "auth",
        "/logout" => "logout",
        "/remote" => "remote",
        "/provider-test-coverage" | "/model-status" => "provider_test_coverage",
        "/z" | "/zz" | "/zzz" | "/zstatus" => "premium",
        _ => return None,
    };
    let mut args = Vec::new();
    match token {
        "/z" => args.push("normal".to_string()),
        "/zz" => args.push("toggle-one".to_string()),
        "/zzz" => args.push("toggle-zero".to_string()),
        "/zstatus" => args.push("status".to_string()),
        _ => {}
    }
    args.extend(words.map(str::to_string));
    Some((command, args))
}
