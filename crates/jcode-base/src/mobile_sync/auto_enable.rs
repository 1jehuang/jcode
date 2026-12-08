//! Automatic mobile sync enablement for entitled signed-in accounts.

use super::*;

/// True when the user previously turned sync off. Older state files have no
/// `opted_out` flag, but a disabled state with a nonzero generation can only
/// come from an explicit disable after an enable.
pub fn user_opted_out(state: &MobileSyncState) -> bool {
    !state.enabled && (state.opted_out || state.generation > 0)
}

/// Turn sync on for signed-in accounts entitled to mobile sync, so the phone
/// app works without the user discovering `jcode mobile enable`. Respects an
/// explicit `jcode mobile disable`. Returns true when sync was enabled.
pub async fn auto_enable_if_entitled(client: &reqwest::Client) -> bool {
    let state = load_state();
    if state.enabled || user_opted_out(&state) {
        return false;
    }
    let Some(api_key) = crate::subscription_catalog::configured_api_key() else {
        return false;
    };
    let api_base = crate::subscription_api::configured_api_base();
    let me = match crate::subscription_api::fetch_subscription_me_with(client, &api_base, &api_key)
        .await
    {
        Ok(me) => me,
        Err(_) => return false,
    };
    if !me.capabilities.mobile_sync {
        return false;
    }
    let _lock = match state_lock() {
        Ok(lock) => lock,
        Err(_) => return false,
    };
    let mut next = load_state();
    if next.enabled || user_opted_out(&next) {
        return false;
    }
    next.enabled = true;
    next.generation = next.generation.wrapping_add(1);
    let Ok(path) = state_path() else {
        return false;
    };
    match storage::write_json_secret(&path, &next) {
        Ok(()) => {
            crate::logging::info("mobile sync enabled automatically for entitled Jcode account");
            true
        }
        Err(error) => {
            crate::logging::warn(&format!("mobile sync auto-enable failed: {error:#}"));
            false
        }
    }
}

/// Check entitlement at startup and every ten minutes while sync is off, so
/// signing in on this computer is enough for the phone app to see sessions.
pub(super) async fn auto_enable_loop() {
    const RETRY: Duration = Duration::from_secs(10 * 60);
    let client = daemon_http_client();
    loop {
        if auto_enable_if_entitled(&client).await {
            PERSISTED.notify_one();
        }
        tokio::time::sleep(RETRY).await;
    }
}

/// The two daemon mobile loops use exactly reqwest's default configuration.
/// Share their TLS configuration and connection pool, not request credentials.
/// Initialization stays eager at loop startup even when mobile sync is disabled.
/// Do not substitute the provider client: its defaults are intentionally different.
pub(crate) fn daemon_http_client() -> reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(reqwest::Client::new).clone()
}
