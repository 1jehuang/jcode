//! TUI-only, credential-free mirror of daemon account usage.
use super::{AccountUsageSnapshot, MultiAccountProviderKind};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

#[derive(Default)]
struct RemoteAccounts {
    generation: u64,
    received: Option<Instant>,
    anthropic: Vec<jcode_protocol::AccountUsageSnapshot>,
    openai: Vec<jcode_protocol::AccountUsageSnapshot>,
}

static REMOTE: OnceLock<Mutex<RemoteAccounts>> = OnceLock::new();

fn try_remote_lock(
    mutex: &Mutex<RemoteAccounts>,
) -> Option<std::sync::MutexGuard<'_, RemoteAccounts>> {
    match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::WouldBlock) => None,
        Err(std::sync::TryLockError::Poisoned(_)) => {
            crate::logging::info("Remote account usage cache poisoned, skipping snapshot");
            None
        }
    }
}

/// Enter daemon-only mode without claiming that a response has arrived.
pub fn clear_remote_account_usage() -> u64 {
    if let Ok(mut state) = REMOTE.get_or_init(Mutex::default).lock() {
        let generation = state.generation.wrapping_add(1);
        *state = RemoteAccounts {
            generation,
            ..Default::default()
        };
        generation
    } else {
        0
    }
}

/// Capture the current connection generation before reading advisory disk data.
pub(super) fn remote_account_usage_generation() -> u64 {
    REMOTE
        .get_or_init(Mutex::default)
        .lock()
        .map(|state| state.generation)
        .unwrap_or(0)
}

/// An empty authoritative response is received; an initial reset is not.
pub fn remote_account_usage_received() -> bool {
    REMOTE
        .get()
        .and_then(try_remote_lock)
        .is_some_and(|state| state.received.is_some())
}

/// Enable daemon-only usage reads, even when the daemon reports no accounts.
/// Empty vectors here are an authoritative response. Use `clear_remote_account_usage`
/// on connection changes so pending startup data remains distinguishable.
pub fn set_remote_account_usage(
    anthropic: Vec<jcode_protocol::AccountUsageSnapshot>,
    openai: Vec<jcode_protocol::AccountUsageSnapshot>,
) {
    set_remote_account_usage_with_age(anthropic, openai, std::time::Duration::ZERO);
}

pub(super) fn set_remote_account_usage_with_age(
    anthropic: Vec<jcode_protocol::AccountUsageSnapshot>,
    openai: Vec<jcode_protocol::AccountUsageSnapshot>,
    age: std::time::Duration,
) {
    if let Ok(mut state) = REMOTE.get_or_init(Mutex::default).lock() {
        *state = RemoteAccounts {
            generation: state.generation.wrapping_add(1),
            received: Instant::now().checked_sub(age),
            anthropic,
            openai,
        };
    }
}

pub(super) fn import_remote_account_usage(
    generation: u64,
    anthropic: Vec<jcode_protocol::AccountUsageSnapshot>,
    openai: Vec<jcode_protocol::AccountUsageSnapshot>,
    age: std::time::Duration,
) -> bool {
    let Ok(mut state) = REMOTE.get_or_init(Mutex::default).lock() else {
        return false;
    };
    state.import_snapshot(generation, anthropic, openai, age)
}

impl RemoteAccounts {
    fn import_snapshot(
        &mut self,
        generation: u64,
        anthropic: Vec<jcode_protocol::AccountUsageSnapshot>,
        openai: Vec<jcode_protocol::AccountUsageSnapshot>,
        age: std::time::Duration,
    ) -> bool {
        if self.generation != generation || self.received.is_some() {
            return false;
        }
        self.received = Instant::now().checked_sub(age);
        self.anthropic = anthropic;
        self.openai = openai;
        true
    }
}

/// Daemon-reported OAuth accounts `(anthropic, openai)`, once a response arrived.
pub fn remote_account_list() -> Option<(Vec<AccountUsageSnapshot>, Vec<AccountUsageSnapshot>)> {
    let state = try_remote_lock(REMOTE.get()?)?;
    let age = state.received?.elapsed();
    let convert = |provider, list: &[jcode_protocol::AccountUsageSnapshot]| {
        list.iter()
            .map(|data| account_snapshot(provider, data, age))
            .collect()
    };
    Some((
        convert(MultiAccountProviderKind::Anthropic, &state.anthropic),
        convert(MultiAccountProviderKind::OpenAI, &state.openai),
    ))
}

pub(super) fn cached(
    provider: MultiAccountProviderKind,
    label: &str,
) -> Option<Option<AccountUsageSnapshot>> {
    let remote = REMOTE.get()?;
    // Once enabled, contention or expired data must never fall back to local credentials.
    let Ok(state) = remote.try_lock() else {
        return Some(None);
    };
    Some(state.lookup(provider, label, Instant::now()))
}

impl RemoteAccounts {
    fn lookup(
        &self,
        provider: MultiAccountProviderKind,
        label: &str,
        now: Instant,
    ) -> Option<AccountUsageSnapshot> {
        let age = now.duration_since(self.received?);
        if age > REMOTE_TTL {
            return None;
        }
        let accounts = match provider {
            MultiAccountProviderKind::Anthropic => &self.anthropic,
            MultiAccountProviderKind::OpenAI => &self.openai,
        };
        let data = accounts.iter().find(|data| data.label == label.trim())?;
        Some(account_snapshot(provider, data, age))
    }
}

const REMOTE_TTL: std::time::Duration =
    std::time::Duration::from_secs(super::CACHE_DURATION.as_secs() + 60);

fn account_snapshot(
    provider: MultiAccountProviderKind,
    data: &jcode_protocol::AccountUsageSnapshot,
    age: std::time::Duration,
) -> AccountUsageSnapshot {
    let mut snapshot = AccountUsageSnapshot {
        additional_windows: data.additional_windows.clone(),
        label: data.label.clone(),
        email: data.email.clone(),
        exhausted: data.exhausted,
        primary_label: data.primary_label.clone(),
        five_hour_ratio: data.five_hour_ratio,
        secondary_label: data.secondary_label.clone(),
        seven_day_ratio: data.seven_day_ratio,
        resets_at: data.resets_at.clone(),
        error: data.error.clone(),
    };
    if provider == MultiAccountProviderKind::Anthropic {
        let expired = age > REMOTE_TTL;
        if expired || super::display::reset_timestamp_passed(data.resets_at.as_deref()) {
            // The wire format has only one reset for the two primary windows.
            snapshot.five_hour_ratio = None;
            snapshot.seven_day_ratio = None;
            snapshot.resets_at = None;
            snapshot.exhausted = false;
        }
        snapshot.additional_windows.retain(|w| {
            !expired && !super::display::reset_timestamp_passed(w.resets_at.as_deref())
        });
        if expired {
            snapshot
                .error
                .get_or_insert_with(|| super::STALE_USAGE_NOTICE.into());
        }
    }
    snapshot
}

/// Daemon-reported banked resets for one account, when the daemon knows them.
pub fn remote_account_banked_resets(
    provider: MultiAccountProviderKind,
    label: &str,
) -> Option<super::AccountBankedResets> {
    let state = try_remote_lock(REMOTE.get()?)?;
    state.received?;
    let accounts = match provider {
        MultiAccountProviderKind::Anthropic => &state.anthropic,
        MultiAccountProviderKind::OpenAI => &state.openai,
    };
    let data = accounts.iter().find(|data| data.label == label.trim())?;
    if data.banked_resets.is_none() && data.banked_next_at.is_none() {
        return None;
    }
    Some(super::AccountBankedResets {
        available: data.banked_resets.unwrap_or(0),
        next_available_at: data.banked_next_at.clone(),
        expires_at: data.banked_expires_at.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_inventory_keeps_identity_but_not_expired_quota() {
        let mut data: jcode_protocol::AccountUsageSnapshot =
            serde_json::from_value(serde_json::json!({
                "label": "account", "exhausted": true, "five_hour_ratio": 1.0
            }))
            .unwrap();
        fn snapshot(
            data: &jcode_protocol::AccountUsageSnapshot,
            age: std::time::Duration,
        ) -> AccountUsageSnapshot {
            account_snapshot(MultiAccountProviderKind::Anthropic, data, age)
        }
        assert_eq!(
            snapshot(&data, std::time::Duration::ZERO).five_hour_ratio,
            Some(1.0)
        );
        let old = snapshot(&data, REMOTE_TTL + std::time::Duration::from_secs(1));
        assert_eq!(old.label, "account");
        assert!(old.error.unwrap().contains("stale"));
        assert!(!old.exhausted);
        assert!(old.five_hour_ratio.is_none());
        data.resets_at = Some("2000-01-01T00:00:00Z".into());
        assert!(
            snapshot(&data, std::time::Duration::ZERO)
                .five_hour_ratio
                .is_none()
        );
    }

    #[test]
    fn delayed_snapshot_cannot_overwrite_live_or_reconnected_usage() {
        let mut state = RemoteAccounts {
            generation: 7,
            ..Default::default()
        };
        let age = std::time::Duration::from_secs(20);
        assert!(!state.import_snapshot(6, Vec::new(), Vec::new(), age));
        assert!(state.received.is_none());
        assert!(state.import_snapshot(7, Vec::new(), Vec::new(), age));
        assert!(state.received.unwrap().elapsed() >= age);
        // Even an empty live response is authoritative over a startup hint.
        state.received = Some(Instant::now());
        assert!(!state.import_snapshot(7, Vec::new(), Vec::new(), age));
        state.generation = 8;
        state.received = None;
        assert!(!state.import_snapshot(7, Vec::new(), Vec::new(), age));
        assert!(state.import_snapshot(8, Vec::new(), Vec::new(), age));
    }

    #[test]
    fn connection_reset_is_not_an_empty_authoritative_response() {
        clear_remote_account_usage();
        assert!(!remote_account_usage_received());
        assert!(matches!(
            cached(MultiAccountProviderKind::OpenAI, "local"),
            Some(None)
        ));
        set_remote_account_usage(Vec::new(), Vec::new());
        assert!(remote_account_usage_received());
        clear_remote_account_usage();
        assert!(!remote_account_usage_received());
    }

    #[test]
    fn empty_remote_and_expired_remote_are_unknown() {
        let now = Instant::now();
        let mut state = RemoteAccounts {
            received: Some(now),
            ..Default::default()
        };
        assert!(
            state
                .lookup(MultiAccountProviderKind::OpenAI, "local-only", now)
                .is_none()
        );
        state.openai.push(jcode_protocol::AccountUsageSnapshot {
            additional_windows: vec![jcode_protocol::AccountUsageWindow {
                label: "Future monthly".into(),
                usage_ratio: 0.23,
                resets_at: None,
            }],
            label: "remote".into(),
            email: None,
            exhausted: false,
            primary_label: Some("5h".into()),
            five_hour_ratio: Some(0.4),
            secondary_label: None,
            seven_day_ratio: None,
            resets_at: None,
            error: None,
            banked_resets: None,
            banked_expires_at: None,
            banked_next_at: None,
        });
        assert_eq!(
            state
                .lookup(MultiAccountProviderKind::OpenAI, "remote", now)
                .unwrap()
                .five_hour_ratio,
            Some(0.4)
        );
        assert_eq!(
            state
                .lookup(MultiAccountProviderKind::OpenAI, "remote", now)
                .unwrap()
                .additional_windows,
            state.openai[0].additional_windows,
        );
        assert!(
            state
                .lookup(MultiAccountProviderKind::Anthropic, "remote", now)
                .is_none()
        );
        assert!(
            state
                .lookup(
                    MultiAccountProviderKind::OpenAI,
                    "remote",
                    now + std::time::Duration::from_secs(361)
                )
                .is_none()
        );
    }
}
