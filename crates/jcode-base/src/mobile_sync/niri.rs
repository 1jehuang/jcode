//! One layout-only reporter per Jcode home for all local daemon sockets. It
//! neither establishes phone presence nor polls for or handles phone commands.

mod desktop;
#[cfg(test)]
mod tests;

use super::{daemon_http_client, load_state_snapshot, locks, machine_name, session_source};
use crate::{
    mobile_runner::MAX_REPORTED_SESSIONS, storage, subscription_api, subscription_catalog,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::num::{NonZeroU16, NonZeroU64};
use std::path::Path;
use std::time::{Duration, Instant};

// Order matters when multiple windows display one session: focused first,
// then active, then a stable tie-break independent of directory enumeration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Layout {
    focused: bool,
    active: bool,
    output: NonZeroU16,
    workspace: NonZeroU16,
    column: NonZeroU16,
    row: NonZeroU16,
    #[serde(skip_serializing_if = "Option::is_none")]
    focused_at_ms: Option<NonZeroU64>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
struct Placement {
    session_id: String,
    // Explicitly clear old positions for floating or ambiguous windows.
    #[serde(skip_serializing_if = "Option::is_none")]
    layout: Option<Layout>,
}

#[derive(Serialize)]
struct Report<'a> {
    machine: &'a str,
    sessions: &'a [Placement],
}

#[derive(Deserialize)]
struct Acknowledgement {
    ok: bool,
}

async fn generation() -> Result<Option<u64>> {
    Ok(tokio::task::spawn_blocking(|| {
        let state = load_state_snapshot();
        (state.enabled && !state.phone_messages_off && session_source() == "local")
            .then_some(state.generation)
    })
    .await?)
}

async fn upload(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    machine: &str,
    sessions: &[Placement],
    enabled_at: u64,
) -> Result<()> {
    ensure!(
        (1..=200).contains(&machine.chars().count()),
        "invalid machine name"
    );
    for sessions in sessions.chunks(MAX_REPORTED_SESSIONS) {
        // Re-check after the IPC/metadata reads and between batches. Don't
        // send stale observations across opt-out, logout or an account change.
        if generation().await? != Some(enabled_at)
            || subscription_catalog::configured_api_key().as_deref() != Some(key)
            || subscription_api::configured_api_base() != base
        {
            return Ok(());
        }
        let ack = client
            .post(format!("{base}/mobile/commands/layout-local"))
            .bearer_auth(key)
            .json(&Report { machine, sessions })
            .timeout(Duration::from_secs(8))
            .send()
            .await?
            .error_for_status()?
            .json::<Acknowledgement>()
            .await?;
        ensure!(ack.ok, "layout not accepted");
    }
    Ok(())
}

async fn report_while_owner(path: &Path, focus: &mut desktop::FocusTimes) -> Result<()> {
    let home = storage::jcode_dir()?;
    let Some(_lease) = locks::try_layout_lock(&home)? else {
        return Ok(());
    };
    let machine = machine_name();
    let mut last: Option<(Instant, Vec<Placement>)> = None;
    while storage::jcode_dir()? == home {
        let Some(enabled_at) = generation().await? else {
            break;
        };
        let Some(key) = subscription_catalog::configured_api_key() else {
            break;
        };
        let base = subscription_api::configured_api_base();
        let sessions = desktop::snapshot(path, focus).await?;
        // Send changes promptly. Refresh unchanged layout well inside its
        // 45-second lifetime, including when a live heartbeat arrived later.
        if last
            .as_ref()
            .is_none_or(|(at, sent)| at.elapsed() >= Duration::from_secs(15) || *sent != sessions)
        {
            if !sessions.is_empty() {
                upload(
                    &daemon_http_client(),
                    &base,
                    &key,
                    &machine,
                    &sessions,
                    enabled_at,
                )
                .await?;
            }
            last = Some((Instant::now(), sessions));
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    Ok(())
}

/// Used both by new local daemons and by the standalone companion for
/// already-running clients. A stale compositor socket yields to another peer.
pub async fn run() {
    let Some(path) = jcode_env::var_os("NIRI_SOCKET") else {
        return;
    };
    if session_source() != "local" {
        return;
    }
    let mut focus = desktop::FocusTimes::default();
    loop {
        if report_while_owner(Path::new(&path), &mut focus)
            .await
            .is_err()
        {
            // Never log raw IPC, credentials, endpoint paths or session IDs.
            crate::logging::debug("niri mobile layout report failed");
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

/// Count-only diagnostics for the companion. No POST, no command claims.
pub async fn summary(verify: bool) -> Result<String> {
    let path = jcode_env::var_os("NIRI_SOCKET").context("niri is not running")?;
    let sessions = desktop::snapshot(Path::new(&path), &mut desktop::FocusTimes::default()).await?;
    let positions: Vec<_> = sessions.iter().filter_map(|entry| entry.layout).collect();
    let workspaces: BTreeSet<_> = positions.iter().map(|p| (p.output, p.workspace)).collect();
    let mut result = format!(
        "sessions={} positioned={} workspaces={} focused={} active={} focus_times={}",
        sessions.len(),
        positions.len(),
        workspaces.len(),
        positions.iter().filter(|p| p.focused).count(),
        positions.iter().filter(|p| p.active).count(),
        positions
            .iter()
            .filter(|p| p.focused_at_ms.is_some())
            .count()
    );
    if verify {
        #[derive(Deserialize)]
        struct Inventory {
            sessions: Vec<Session>,
        }
        #[derive(Deserialize)]
        struct Session {
            session_id: String,
            source: String,
            #[serde(default)]
            live: bool,
            layout: Option<Layout>,
        }
        ensure!(
            generation().await?.is_some(),
            "local mobile presence is disabled"
        );
        let key = subscription_catalog::configured_api_key()
            .context("sign in with jcode account login")?;
        let base = subscription_api::configured_api_base();
        let response: Inventory = daemon_http_client()
            .get(format!("{base}/mobile/sessions"))
            .query(&[("limit", 1), ("include_live", 1)])
            .bearer_auth(key)
            .timeout(Duration::from_secs(8))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let mut live = 0;
        let mut matching = 0;
        let mut remote_focus_times = 0;
        let now_ms = chrono::Utc::now().timestamp_millis();
        for remote in response
            .sessions
            .into_iter()
            .filter(|s| s.source == "local" && s.live)
        {
            if let Some(local) = sessions.iter().find(|s| s.session_id == remote.session_id) {
                live += 1;
                if let (Some(local), Some(remote)) = (local.layout, remote.layout) {
                    // A fresh diagnostic process cannot reconstruct a suspend
                    // between the original observation and this check.
                    let plausible = remote
                        .focused_at_ms
                        .is_some_and(|t| i64::try_from(t.get()).is_ok_and(|t| t <= now_ms));
                    remote_focus_times += usize::from(plausible);
                    let expected = Layout {
                        focused_at_ms: remote.focused_at_ms,
                        ..local
                    };
                    matching += usize::from(
                        expected == remote && (local.focused_at_ms.is_none() || plausible),
                    );
                }
            }
        }
        result.push_str(&format!(
            " live={live} matching={matching} remote_focus_times={remote_focus_times}"
        ));
    }
    Ok(result)
}
