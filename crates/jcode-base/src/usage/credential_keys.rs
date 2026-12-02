//! Credential identity for quota lookups; renderers only read this in-memory index.
use super::*;
use std::sync::{LazyLock, RwLock as StdRwLock};

#[derive(Default)]
struct Credentials {
    keys: HashMap<String, String>,
    active: Option<String>,
    selected_key: Option<String>,
}
static CREDENTIALS: LazyLock<StdRwLock<Credentials>> = LazyLock::new(Default::default);
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) fn anthropic_usage_generation() -> u64 {
    GENERATION.load(Ordering::SeqCst)
}

pub(crate) fn update_anthropic_usage_credentials<'a>(
    accounts: impl Iterator<Item = (&'a str, &'a str)>,
    active: Option<String>,
) {
    let next = Credentials {
        keys: accounts
            .filter(|(_, token)| !token.trim().is_empty())
            .map(|(label, token)| (label.to_owned(), anthropic_usage_cache_key(token, None)))
            .collect(),
        active,
        selected_key: None,
    };
    {
        let mut current = CREDENTIALS
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if current.keys == next.keys && current.active == next.active {
            return;
        }
        *current = next;
        GENERATION.fetch_add(1, Ordering::SeqCst);
    }
    invalidate_active();
}

fn invalidate_active() {
    super::accessors::invalidate_active_anthropic_usage();
    if let Some(cache) = super::PROVIDER_USAGE_CACHE.get()
        && let Ok(mut reports) = cache.lock()
    {
        reports.clear();
    }
}

pub(crate) fn observe_selected_key(key: Option<&str>) {
    {
        let mut current = CREDENTIALS
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if current.selected_key.as_deref() == key {
            return;
        }
        current.selected_key = key.map(str::to_owned);
        GENERATION.fetch_add(1, Ordering::SeqCst);
    }
    invalidate_active();
}

pub(super) fn current_key_for_label(label: &str) -> Option<String> {
    let Ok(current) = CREDENTIALS.try_read() else {
        return None;
    };
    current.keys.get(label).cloned()
}

/// The same credential shares one cache across labels, imports and renames.
/// A replacement login cannot inherit quota merely by reusing its label.
pub(super) fn anthropic_usage_cache_key(
    access_token: &str,
    _account_label: Option<&str>,
) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "token:sha256:{}",
        hex::encode(Sha256::digest(access_token.trim().as_bytes()))
    )
}

pub(super) fn key_is_current(key: &str) -> bool {
    let Ok(current) = CREDENTIALS.try_read() else {
        return false;
    };
    current.selected_key.as_deref() == Some(key)
}

/// Only the verified refresh commit may retain quota/backoff for a rotated token.
pub(crate) fn carry_anthropic_usage_across_token_refresh(old_access: &str, new_access: &str) {
    if old_access.trim().is_empty() || old_access == new_access {
        return;
    }
    let from = anthropic_usage_cache_key(old_access, None);
    let to = anthropic_usage_cache_key(new_access, None);
    if let Ok(mut cache) = super::cache::anthropic_usage_cache().lock()
        && let Some(data) = cache.remove(&from)
    {
        if let Some(current) = cache.get_mut(&to) {
            current.refresh_after = current
                .refresh_after
                .into_iter()
                .chain(data.refresh_after)
                .max();
        } else {
            cache.insert(to.clone(), data);
        }
    }
    super::disk_cache::rename(&from, &to);
}
