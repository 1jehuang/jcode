use super::{JcodeAuthFile, jcode_path};
use anyhow::{Context, Result};
use jcode_provider_core::AccountPin;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const FIELD: &str = "_claude_source_bindings";
pub(super) type Bindings = BTreeMap<String, AccountPin>;

pub(super) fn bindings(value: &Value) -> Result<Bindings> {
    anyhow::ensure!(value.is_object(), "Invalid Claude auth container");
    let bindings = match value.get(FIELD) {
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|_| anyhow::anyhow!("Invalid private Claude source bindings"))?,
        None => Bindings::new(),
    };
    validate(&bindings)?;
    Ok(bindings)
}

pub(in crate::auth) fn validate_private_field(value: &Value) -> Result<()> {
    bindings(value).map(|_| ())
}

fn validate(bindings: &Bindings) -> Result<()> {
    for (key, pin) in bindings {
        anyhow::ensure!(
            key.strip_prefix("claude-grant:").unwrap_or(key).len() == 64
                && hex::decode(key.strip_prefix("claude-grant:").unwrap_or(key)).is_ok(),
            "Invalid private Claude source key"
        );
        anyhow::ensure!(
            pin.record_id
                .as_deref()
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok()),
            "Private Claude source binding requires a record UUID"
        );
    }
    Ok(())
}

pub(super) fn save(auth: &JcodeAuthFile, additions: &Bindings) -> Result<()> {
    let _lock = crate::auth::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json")?;
    let path = jcode_path()?;
    let current: Value = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .context("Could not read current Claude auth container")?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(error) => return Err(error.into()),
    };
    let mut retained = bindings(&current)?;
    let current_ids: BTreeSet<&str> = current["anthropic_accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|account| account["record_id"].as_str())
        .collect();
    for account in &auth.anthropic_accounts {
        if let Some(id) = account.record_id.as_deref() {
            anyhow::ensure!(
                !retained
                    .values()
                    .any(|pin| pin.record_id.as_deref() == Some(id))
                    || current_ids.contains(id),
                "A removed Claude source record cannot be restored by a stale write"
            );
        }
    }
    validate(additions)?;
    for (key, pin) in additions {
        anyhow::ensure!(
            auth.anthropic_accounts
                .iter()
                .filter(|account| account.record_id == pin.record_id)
                .count()
                == 1,
            "Claude source admission record is unavailable or ambiguous"
        );
        if let Some(previous) = retained.get(key) {
            anyhow::ensure!(
                previous.record_id == pin.record_id,
                "Claude source admission record was replaced"
            );
        }
        retained.insert(key.clone(), pin.clone());
    }
    // Only on-disk local proofs and checked admission deltas are authoritative.
    let mut clean = auth.clone();
    clean.anthropic = None;
    clean.source_bindings.clear();
    let mut value = serde_json::to_value(clean)?;
    if !retained.is_empty() {
        value[FIELD] = serde_json::to_value(retained)?;
    }
    #[cfg(test)]
    checkpoint(Phase::BeforePrimaryWrite)?;
    crate::storage::write_json_secret(&path, &value)?;
    crate::usage::update_anthropic_usage_credentials(
        auth.anthropic_accounts
            .iter()
            .map(|account| (account.label.as_str(), account.access.as_str())),
        crate::auth::account_store::active_account_label(
            super::get_active_account_override(),
            auth.active_anthropic_account.clone(),
            &auth.anthropic_accounts,
            |account| account.label.as_str(),
        ),
    );
    Ok(())
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::auth) enum Phase {
    BeforePrimaryWrite,
    SourcePublished,
}

#[cfg(test)]
thread_local! {
    static HOOK: std::cell::Cell<Option<fn(Phase) -> Result<()>>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(in crate::auth) struct TestHook(Option<fn(Phase) -> Result<()>>);

#[cfg(test)]
impl TestHook {
    pub(in crate::auth) fn set(hook: fn(Phase) -> Result<()>) -> Self {
        Self(HOOK.with(|current| current.replace(Some(hook))))
    }
}

#[cfg(test)]
impl Drop for TestHook {
    fn drop(&mut self) {
        HOOK.with(|current| current.set(self.0));
    }
}

#[cfg(test)]
pub(super) fn checkpoint(phase: Phase) -> Result<()> {
    HOOK.with(|current| current.get().map_or(Ok(()), |hook| hook(phase)))
}

#[cfg(test)]
#[path = "claude_source_store_tests.rs"]
mod tests;
