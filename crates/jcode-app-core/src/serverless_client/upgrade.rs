//! Runtime identity is display metadata. Only the official endpoint's direct
//! compatibility response can trigger the local, release-verified installer.
use super::DEFAULT_SERVERLESS_URL;
use anyhow::{Result, ensure};
use jcode_serverless::gateway::upgrade::{CAPABILITY, Notice, PROTOCOL, Runtime, Stage};
use serde_json::Value;
use std::time::{Duration, Instant};

fn incompatible(health: &Value) -> Result<Option<Runtime>> {
    let advertised = health["capabilities"]
        .as_array()
        .is_some_and(|caps| caps.iter().any(|c| c == CAPABILITY));
    if !advertised {
        return Ok(None); // legacy gateway
    }
    let invalid = || {
        anyhow::anyhow!("Cannot verify the Cloud runtime protocol. No inference request was sent.")
    };
    let runtime: Runtime =
        serde_json::from_value(health["runtime"].clone()).map_err(|_| invalid())?;
    ensure!(runtime.valid(), invalid());
    Ok((!runtime.accepts(PROTOCOL)).then_some(runtime))
}

pub(super) async fn preflight(health: &Value, gateway: &str, direct: bool) -> Result<()> {
    if let Some(runtime) = incompatible(health)? {
        ensure!(
            direct,
            "Cannot verify the Cloud runtime after a redirect. No inference request was sent."
        );
        anyhow::bail!(
            "{} No inference request was sent.",
            guidance(gateway, &runtime).await
        );
    }
    Ok(())
}

/// Only a direct HTTP refusal can retire an initial witness. Never inspect a
/// stream terminal, provider error string or tool result for this envelope.
pub(super) fn refusal(body: &str) -> Option<Runtime> {
    #[derive(serde::Deserialize)]
    struct Refusal {
        error: String,
        runtime: Runtime,
    }
    let Ok(reply) = serde_json::from_str::<Refusal>(body) else {
        return None;
    };
    (reply.error == "client_upgrade_required"
        && reply.runtime.valid()
        && !reply.runtime.accepts(PROTOCOL))
    .then_some(reply.runtime)
}

// Serialize installers from different sessions. A cancelled waiter must not
// drop the activation after a blocking download has already changed channels.
static CHECK: tokio::sync::Mutex<Option<(u16, Instant, Option<String>)>> =
    tokio::sync::Mutex::const_new(None);

async fn install(minimum: u16) -> Option<String> {
    let mut check = CHECK.lock().await;
    if let Some((prior, at, result)) = check.as_ref()
        && *prior == minimum
        && at.elapsed() < Duration::from_secs(120)
    {
        return result.clone();
    }
    let result = match crate::update::stage_cloud_protocol_update(minimum).await {
        Ok(Some(staged)) => {
            let detail = format!(
                "Installed verified Jcode {} (protocol v{}).",
                staged.version, staged.protocol
            );
            let next = if crate::server::activate_cloud_client(staged) {
                "The Cloud relay will reload after active sessions and background commands finish."
            } else {
                "Restart Jcode to use it."
            };
            Some(format!("{detail} {next}"))
        }
        Ok(None) => None,
        Err(_) => {
            crate::logging::warn(
                "Could not verify and install an official Cloud-compatible release",
            );
            None
        }
    };
    *check = Some((minimum, Instant::now(), result.clone()));
    result
}

pub(super) async fn guidance(gateway: &str, runtime: &Runtime) -> String {
    if gateway == DEFAULT_SERVERLESS_URL
        && !runtime.accepts(PROTOCOL)
        && let Ok(Some(update)) = tokio::spawn(install(runtime.min_protocol)).await
    {
        return format!(
            "Cloud v{} ({}) requires protocol v{} or newer. {update}",
            runtime.semver, runtime.revision, runtime.min_protocol
        );
    }
    runtime.instruction(PROTOCOL)
}

fn still_front(health: &Value, target: &Runtime) -> bool {
    // Drain targets include the routes independently checked by the controller.
    // /health advertises these separately, not as part of its build identity.
    let mut expected = target.clone();
    let routes = std::mem::take(&mut expected.handoffs);
    health["ok"] == true
        && matches!(incompatible(health), Ok(Some(front)) if front == expected)
        && health["capabilities"]
            .as_array()
            .is_some_and(|caps| routes.iter().all(|route| caps.iter().any(|c| c == route)))
}

/// The installer may spend minutes downloading the current and new archives.
/// A rollback during that interval must leave the existing installation alone.
pub(crate) fn protocol_still_required(
    client: &reqwest::blocking::Client,
    minimum: u16,
) -> Result<bool> {
    let url = format!("{DEFAULT_SERVERLESS_URL}/health");
    let reply = client.get(&url).send()?;
    if reply.status() != reqwest::StatusCode::OK || reply.url().as_str() != url {
        return Ok(false);
    }
    let health: Value = serde_json::from_reader(std::io::Read::take(reply, 128 * 1024))?;
    Ok(health["ok"] == true && incompatible(&health)?.is_some_and(|r| r.min_protocol == minimum))
}

/// Verify that the advertised successor is still the public front. A buffered
/// frame from a rolled-back deployment must not start a stale update. Do not
/// delay draining SSE or hold a sender that would keep a finished turn open.
pub(super) fn live(notice: &Notice) {
    if notice.stage != Stage::ClientUpdate || !notice.current.valid() {
        return;
    }
    let Some(target) = notice
        .target
        .as_ref()
        .filter(|r| r.valid() && !r.accepts(PROTOCOL))
    else {
        return;
    };
    let target = target.clone();
    tokio::spawn(async move {
        let url = format!("{DEFAULT_SERVERLESS_URL}/health");
        let Ok(client) = super::build_client(DEFAULT_SERVERLESS_URL, None) else {
            return;
        };
        let Ok(reply) = client
            .get(&url)
            .timeout(Duration::from_secs(10))
            .send()
            .await
        else {
            return;
        };
        if reply.status() == reqwest::StatusCode::OK
            && reply.url().as_str() == url
            && let Ok(health) = reply.json::<Value>().await
            && still_front(&health, &target)
        {
            let message = guidance(DEFAULT_SERVERLESS_URL, &target).await;
            crate::logging::info(&message);
        }
    });
}

pub(super) fn detail(notice: &Notice) -> Option<String> {
    if !notice.current.valid() || notice.target.as_ref().is_some_and(|t| !t.valid()) {
        return None;
    }
    let current = &notice.current;
    let mut identity = format!(
        "Cloud v{} ({}) · protocol v{}",
        current.semver,
        current.revision,
        current.protocol.min(PROTOCOL)
    );
    if let Some(next) = &notice.target {
        identity.push_str(&format!(
            " → v{} ({}) · requires v{}+",
            next.semver, next.revision, next.min_protocol
        ));
    }
    let reason = match notice.stage {
        Stage::Running => return Some(identity),
        Stage::Waiting => "waiting for a safe checkpoint",
        Stage::Moving => "moving at a completed checkpoint",
        Stage::ClientUpdate => {
            "finishing here. Verified auto-updates apply when idle. Otherwise upgrade or rebuild Jcode and reconnect"
        }
        Stage::CheckpointMismatch => "finishing here: incompatible checkpoint format",
        Stage::ConnectionBound => "finishing here: this connection cannot resume",
        Stage::GrantExpiring => "finishing here: grant expires too soon",
        Stage::UnknownOutcome => "finishing here: tool outcome unconfirmed, no replay",
        Stage::WaitingForTasks => "waiting for background work or swarm members",
        Stage::WaitingForInput => "waiting for queued input to settle",
        Stage::WorkspaceBound => "waiting for the selected workspace",
        Stage::AuthorizationBound => "waiting for transferable authorization",
        Stage::StateTooLarge => "waiting for a smaller checkpoint",
        Stage::Unknown => "migration pending",
    };
    Some(format!("{identity} · {reason}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn runtime(minimum: u16) -> Runtime {
        Runtime {
            revision: "abcdef123".into(),
            semver: "99.0.1".into(),
            protocol: PROTOCOL + 1,
            min_protocol: minimum,
            checkpoint: 1,
            handoffs: Vec::new(),
        }
    }
    #[tokio::test]
    async fn only_incompatible_protocol_requires_upgrade() {
        let mut health = json!({"capabilities":[CAPABILITY], "runtime":runtime(PROTOCOL)});
        preflight(&health, "https://custom", true).await.unwrap();
        health["runtime"] = json!(runtime(PROTOCOL + 1));
        let refusal = preflight(&health, "https://custom", true)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            refusal.contains("abcdef123")
                && refusal.contains("rebuild")
                && refusal.contains("No inference request")
        );
        assert!(
            preflight(&health, DEFAULT_SERVERLESS_URL, false)
                .await
                .is_err()
        );
        health["runtime"]["protocol"] = json!(0);
        assert!(incompatible(&health).is_err());
        health["capabilities"] = json!([]);
        assert!(incompatible(&health).unwrap().is_none());
    }
    #[test]
    fn a_live_upgrade_requires_the_same_front_including_verified_routes() {
        use jcode_serverless::gateway::upgrade::{MOBILE, WORKSPACE};
        let mut target = runtime(PROTOCOL + 1);
        let mut health =
            json!({"ok":true, "capabilities":[CAPABILITY, MOBILE, WORKSPACE], "runtime":target});
        target.handoffs = vec![MOBILE.into(), WORKSPACE.into()];
        assert!(still_front(&health, &target));
        health["runtime"]["revision"] = json!("123456789");
        assert!(!still_front(&health, &target));
        health["runtime"] = json!(runtime(PROTOCOL + 1));
        health["capabilities"] = json!([CAPABILITY, WORKSPACE]);
        assert!(!still_front(&health, &target));
        health["runtime"] = json!(runtime(PROTOCOL));
        assert!(!still_front(&health, &target));
    }
    #[test]
    fn only_an_exact_upgrade_envelope_is_evidence() {
        let mut error = json!({"error":"client_upgrade_required", "runtime": runtime(PROTOCOL+1)});
        assert!(refusal(&error.to_string()).is_some());
        assert!(refusal(&format!("execution failed: {error}")).is_none());
        error["runtime"] = json!(runtime(PROTOCOL));
        assert!(refusal(&error.to_string()).is_none());
        error["runtime"] = json!(runtime(PROTOCOL + 1));
        error["error"] = json!("other");
        assert!(refusal(&error.to_string()).is_none());
        error["error"] = json!("client_upgrade_required");
        error["runtime"]["revision"] = json!("\nnot a revision");
        assert!(refusal(&error.to_string()).is_none());
    }
}
