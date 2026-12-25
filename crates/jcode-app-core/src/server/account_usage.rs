//! Daemon-owned OAuth usage polling, shared by every connected client.
//! The agent/session lock and the socket reader are never held during probes.
use crate::mobile_runner::LiveAccountUsage;
use crate::protocol::{AccountUsageSnapshot, ServerEvent};
use std::future::Future;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, mpsc};

// Re-enumerate accounts promptly. Individual endpoint caches own their five
// minute freshness and fifteen minute 429 backoff, independently per account.
const REFRESH: Duration = Duration::from_secs(30);
const WORKER_BACKOFF: Duration = Duration::from_secs(300);
// The TUI polls every five minutes while unfocused. A headless daemon must
// not keep publishing accounts indefinitely after the last client goes away.
const MOBILE_MAX_AGE: Duration = Duration::from_secs(300);

#[derive(Clone, Default)]
struct Snapshot {
    anthropic: Vec<AccountUsageSnapshot>,
    openai: Vec<AccountUsageSnapshot>,
}

#[derive(Default)]
struct State {
    snapshot: Snapshot,
    next_fetch: Option<Instant>,
    sample: Option<(Instant, u64)>,
}

impl State {
    fn due(&self, now: Instant) -> bool {
        self.next_fetch.is_none_or(|deadline| now >= deadline)
    }
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static STARTUP_PUBLISHER: OnceLock<crate::usage::AccountUsageStartupPublisher> = OnceLock::new();

/// Bind publication to the real listener generation. This only captures local
/// socket metadata; it neither probes endpoints nor waits for the usage worker.
pub(super) fn initialize_startup_snapshot(socket: &std::path::Path, instance_id: &str) {
    if let Some(publisher) = crate::usage::AccountUsageStartupPublisher::new(socket, instance_id) {
        let _ = STARTUP_PUBLISHER.set(publisher);
    }
}

async fn publish_startup_snapshot(snapshot: &Snapshot) {
    let Some(publisher) = STARTUP_PUBLISHER.get().cloned() else {
        return;
    };
    let snapshot = snapshot.clone();
    if let Err(error) = tokio::task::spawn_blocking(move || {
        if let Err(error) = publisher.publish(&snapshot.anthropic, &snapshot.openai) {
            crate::logging::warn(&format!("Could not publish startup account usage: {error}"));
        }
    })
    .await
    {
        crate::logging::warn(&format!(
            "Startup account usage publisher task failed: {error}"
        ));
    }
}

/// Queue an asynchronous response. The shared mutex covers the entire worker,
/// so simultaneous clients coalesce into one fetch and errors get a retry floor.
pub(super) fn request(id: u64, tx: mpsc::UnboundedSender<ServerEvent>) {
    request_with_refresh(id, tx, false);
}

/// Re-enumerate freshly saved credentials without clearing endpoint caches or
/// provider Retry-After deadlines. Publish directly so the login's client does
/// not have to wait for its next periodic usage poll.
pub(super) fn request_after_auth_change(id: u64, tx: mpsc::UnboundedSender<ServerEvent>) {
    request_with_refresh(id, tx, true);
}

/// Force a daemon-side account usage refresh and startup-snapshot update when
/// usage changed without a direct client `AccountUsage` request (e.g. an SSH
/// remote banked reset).
pub(super) fn refresh_in_background() {
    tokio::spawn(async move {
        let _ = snapshot_with(STATE.get_or_init(Mutex::default), fetch, true).await;
    });
}

/// Current account-router usage as structured runtime command data.
pub(super) async fn runtime_snapshot() -> (Vec<AccountUsageSnapshot>, Vec<AccountUsageSnapshot>) {
    let snapshot = snapshot_with(STATE.get_or_init(Mutex::default), fetch, false).await;
    (snapshot.anthropic, snapshot.openai)
}

/// Unlike runtime_snapshot, presence never starts a fetch or queues behind
/// one. The worker holds its lock throughout OAuth refresh and network I/O.
pub(super) fn cached_mobile_usage() -> LiveAccountUsage {
    mobile_usage_from(STATE.get())
}

fn mobile_usage_from(state: Option<&Mutex<State>>) -> LiveAccountUsage {
    let generation = crate::auth::auth_status_generation();
    let guard = match state.map(Mutex::try_lock) {
        Some(Ok(guard)) => Some(guard),
        // Never wait for a refresh in the presence path.
        Some(Err(_)) | None => None,
    };
    let snapshot = guard.as_ref().filter(|state| {
        state
            .sample
            .is_some_and(|(when, auth)| auth == generation && when.elapsed() < MOBILE_MAX_AGE)
    });
    let usage = match snapshot {
        Some(state) => {
            LiveAccountUsage::from_cached(&state.snapshot.anthropic, &state.snapshot.openai)
        }
        None => LiveAccountUsage::from_cached(&[], &[]),
    };
    if generation != crate::auth::auth_status_generation() {
        return LiveAccountUsage::default();
    }
    usage
}

fn request_with_refresh(id: u64, tx: mpsc::UnboundedSender<ServerEvent>, force: bool) {
    tokio::spawn(async move {
        let snapshot = snapshot_with(STATE.get_or_init(Mutex::default), fetch, force).await;
        let _ = tx.send(ServerEvent::AccountUsage {
            id,
            anthropic: snapshot.anthropic,
            openai: snapshot.openai,
        });
    });
}

async fn snapshot_with<F, Fut>(state: &Mutex<State>, fetch: F, force: bool) -> Snapshot
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Snapshot>,
{
    let mut state = state.lock().await;
    if force || state.due(Instant::now()) {
        // A logout during the fetch invalidates the result for presence too.
        let generation = crate::auth::auth_status_generation();
        match tokio::time::timeout(Duration::from_secs(120), fetch()).await {
            Ok(snapshot) => {
                state.snapshot = snapshot;
                let now = Instant::now();
                state.sample = Some((now, generation));
                state.next_fetch = Some(now + REFRESH);
            }
            Err(error) => {
                crate::logging::warn(&format!("Account usage worker failed: {error}"));
                state.next_fetch = Some(Instant::now() + WORKER_BACKOFF);
                // A worker failure is unknown usage, never an old quota presented as fresh.
                state.snapshot = Snapshot::default();
                state.sample = None;
            }
        }
        publish_startup_snapshot(&state.snapshot).await;
    }
    state.snapshot.clone()
}

async fn fetch() -> Snapshot {
    use crate::usage::MultiAccountProviderKind;
    let (anthropic, openai) = tokio::join!(
        crate::usage::fetch_oauth_account_usage(MultiAccountProviderKind::Anthropic),
        crate::usage::fetch_oauth_account_usage(MultiAccountProviderKind::OpenAI),
    );
    Snapshot {
        anthropic: anthropic
            .into_iter()
            .map(|value| {
                with_banked(
                    wire_snapshot(value, true),
                    MultiAccountProviderKind::Anthropic,
                )
            })
            .collect(),
        openai: openai
            .into_iter()
            .map(|value| {
                with_banked(
                    wire_snapshot(value, false),
                    MultiAccountProviderKind::OpenAI,
                )
            })
            .collect(),
    }
}

fn with_banked(
    mut snapshot: AccountUsageSnapshot,
    provider: crate::usage::MultiAccountProviderKind,
) -> AccountUsageSnapshot {
    if let Some(banked) = crate::usage::cached_account_banked_resets(provider, &snapshot.label) {
        snapshot.banked_resets = Some(banked.available);
        snapshot.banked_expires_at = banked.expires_at;
        snapshot.banked_next_at = banked.next_available_at;
    }
    snapshot
}

fn wire_snapshot(
    value: crate::usage::AccountUsageSnapshot,
    preserve_last_known: bool,
) -> AccountUsageSnapshot {
    let error = value.error.map(|error| {
        let lower = error.to_ascii_lowercase();
        if lower.contains("429")
            || lower.contains("rate limit")
            || lower.contains("too many requests")
        {
            match crate::usage::usage_error_retry_at(&error) {
                Some(at) => format!("Couldn't fetch usage (429: lookup throttled) (retry at {at})"),
                None => "Couldn't fetch usage (429: lookup throttled)".to_string(),
            }
        } else if lower.contains("401") || lower.contains("unauthorized") {
            "Usage authentication failed (401)".to_string()
        } else {
            "Usage unavailable".to_string()
        }
    });
    let failed = error.is_some();
    AccountUsageSnapshot {
        additional_windows: if !failed || preserve_last_known {
            value.additional_windows
        } else {
            Vec::new()
        },
        label: value.label,
        email: value.email,
        exhausted: !failed && value.exhausted,
        extra_usage_enabled: value.extra_usage_enabled,
        primary_label: value.primary_label,
        // Failed snapshots may carry vetted last-known limits for display only.
        // The error remains authoritative for routing and exhaustion.
        five_hour_ratio: (!failed || preserve_last_known)
            .then_some(value.five_hour_ratio)
            .flatten(),
        secondary_label: value.secondary_label,
        five_hour_resets_at: (!failed || preserve_last_known)
            .then_some(value.five_hour_resets_at)
            .flatten(),
        seven_day_resets_at: (!failed || preserve_last_known)
            .then_some(value.seven_day_resets_at)
            .flatten(),
        seven_day_ratio: (!failed || preserve_last_known)
            .then_some(value.seven_day_ratio)
            .flatten(),
        resets_at: value.resets_at,
        // Raw endpoint failures can contain request diagnostics. Only send a safe status.
        error,
        banked_resets: None,
        banked_expires_at: None,
        banked_next_at: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn account(error: Option<&str>) -> crate::usage::AccountUsageSnapshot {
        crate::usage::AccountUsageSnapshot {
            additional_windows: Vec::new(),
            label: "test".into(),
            email: None,
            exhausted: true,
            extra_usage_enabled: false,
            primary_label: None,
            five_hour_ratio: Some(1.0),
            secondary_label: None,
            five_hour_resets_at: None,
            seven_day_resets_at: None,
            seven_day_ratio: None,
            resets_at: None,
            error: error.map(str::to_string),
        }
    }

    #[tokio::test]
    async fn mobile_usage_never_waits_for_a_fetch_or_reuses_logged_out_or_stale_accounts() {
        use serde_json::json;
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let state = Mutex::new(State::default());
        let usage = || serde_json::to_value(mobile_usage_from(Some(&state))).unwrap();
        assert_eq!(usage(), json!([]));
        assert!(state.try_lock().unwrap().next_fetch.is_none());
        let mut cached = account(None);
        cached.email = Some("local@example.test".into());
        let snapshot = Snapshot {
            openai: vec![wire_snapshot(cached, false)],
            anthropic: vec![wire_snapshot(account(Some("HTTP 429 private")), true)],
        };
        snapshot_with(&state, || async { snapshot }, false).await;
        assert_eq!(
            usage(),
            json!([
                {"provider":"openai", "auth_method":"oauth", "email":"l***l@example.test",
                 "status":"exhausted", "windows":[{"label":"5h", "left_pct":0}]},
                {"provider":"anthropic", "auth_method":"oauth", "status":"throttled"}
            ])
        );
        let mut worker = state.try_lock().unwrap();
        assert_eq!(usage(), json!([]));
        let stamp = worker.sample;
        worker.sample = Some((
            Instant::now() - MOBILE_MAX_AGE,
            crate::auth::auth_status_generation(),
        ));
        drop(worker);
        assert_eq!(usage(), json!([]));
        state.try_lock().unwrap().sample = stamp;
        crate::auth::AuthStatus::invalidate_cached_status();
        assert_eq!(usage(), json!([]));
    }

    #[test]
    fn refresh_deadline_and_safe_error_statuses() {
        let now = Instant::now();
        let mut state = State::default();
        assert!(state.due(now));
        state.next_fetch = Some(now + REFRESH);
        assert!(!state.due(now + Duration::from_secs(29)));
        assert!(state.due(now + REFRESH));
        for (raw, safe) in [
            (
                "HTTP 429 secret diagnostic",
                "Couldn't fetch usage (429: lookup throttled)",
            ),
            (
                "HTTP 401 secret diagnostic",
                "Usage authentication failed (401)",
            ),
            ("secret transport diagnostic", "Usage unavailable"),
            (
                "HTTP 429 secret (retry at 2026-01-01T00:00:00Z)",
                "Couldn't fetch usage (429: lookup throttled) (retry at 2026-01-01T00:00:00Z)",
            ),
        ] {
            let account = wire_snapshot(account(Some(raw)), true);
            assert_eq!(account.error.as_deref(), Some(safe));
            assert!(!account.exhausted);
            assert_eq!(account.five_hour_ratio, Some(1.0));
        }
        assert_eq!(
            wire_snapshot(account(None), true).five_hour_ratio,
            Some(1.0)
        );
    }

    #[test]
    fn stale_wire_values_remain_display_only_and_unknown_stays_unknown() {
        let mut known = account(Some("HTTP 429 secret diagnostics"));
        known
            .additional_windows
            .push(crate::protocol::AccountUsageWindow {
                label: "Fable 7d".into(),
                usage_ratio: 0.8,
                resets_at: None,
            });
        known.seven_day_ratio = Some(0.42);
        let stale = wire_snapshot(known.clone(), true);
        assert_eq!(stale.five_hour_ratio, Some(1.0));
        assert_eq!(stale.seven_day_ratio, Some(0.42));
        assert!(stale.error.is_some());
        assert!(!stale.exhausted);
        assert_eq!(stale.additional_windows, known.additional_windows);

        // OpenAI has no equivalent provenance gate yet, so keep its failed
        // wire snapshots unknown rather than broadening this Anthropic fix.
        let unsupported = wire_snapshot(known.clone(), false);
        assert!(unsupported.five_hour_ratio.is_none());
        assert!(unsupported.seven_day_ratio.is_none());
        assert!(unsupported.additional_windows.is_empty());

        known.five_hour_ratio = None;
        known.seven_day_ratio = None;
        let unknown = wire_snapshot(known, true);
        assert!(unknown.five_hour_ratio.is_none());
        assert!(unknown.seven_day_ratio.is_none());
        assert!(unknown.error.is_some());
        assert!(!unknown.exhausted);
    }

    #[tokio::test]
    async fn auth_change_replaces_fresh_login_error_without_waiting_for_poll_deadline() {
        let state = Mutex::new(State {
            snapshot: Snapshot {
                anthropic: vec![wire_snapshot(account(Some("HTTP 401")), true)],
                ..Default::default()
            },
            next_fetch: Some(Instant::now() + REFRESH),
            sample: None,
        });
        let cached = snapshot_with(
            &state,
            || async { panic!("ordinary polls must reuse the fresh daemon snapshot") },
            false,
        )
        .await;
        assert!(cached.anthropic[0].error.is_some());
        let refreshed = snapshot_with(
            &state,
            || async {
                Snapshot {
                    anthropic: vec![wire_snapshot(account(None), true)],
                    ..Default::default()
                }
            },
            true,
        )
        .await;
        assert!(refreshed.anthropic[0].error.is_none());
        assert!(state.lock().await.next_fetch.unwrap() > Instant::now());
        let cached = snapshot_with(
            &state,
            || async { panic!("the auth refresh must restore ordinary polling coalescing") },
            false,
        )
        .await;
        assert_eq!(cached.anthropic, refreshed.anthropic);
    }

    #[tokio::test]
    async fn simultaneous_clients_coalesce_and_receive_same_snapshot() {
        let state = Mutex::new(State::default());
        let calls = AtomicUsize::new(0);
        let worker = || async {
            calls.fetch_add(1, Ordering::SeqCst);
            tokio::task::yield_now().await;
            Snapshot {
                openai: vec![wire_snapshot(account(None), true)],
                ..Default::default()
            }
        };
        let (first, second) = tokio::join!(
            snapshot_with(&state, worker, false),
            snapshot_with(&state, worker, false)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(first.openai, second.openai);
        assert_eq!(first.openai[0].label, "test");
        state.lock().await.next_fetch = Some(Instant::now() - Duration::from_secs(1));
        let refreshed = snapshot_with(&state, worker, false).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(refreshed.openai, first.openai);
    }
}
