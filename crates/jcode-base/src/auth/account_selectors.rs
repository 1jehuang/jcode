//! Resolve startup choices on the host that owns the saved accounts.
use super::{account_pins, claude, codex};
use anyhow::{Context, Result};
use jcode_provider_core::{AccountPin, AccountProviderKind as Kind};
use std::collections::BTreeMap;

/// Metadata-only bootstrap correlation; selectors are resolved by the runtime host.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartupAccountRequest {
    pub attempt: String,
    pub client_instance_id: String,
    pub target_session_id: Option<String>,
    pub selectors: Vec<String>,
    pub model: Option<String>,
}

/// Capture identity before startup waits; a later rename may update its label.
pub fn resolve(values: &[String]) -> Result<BTreeMap<String, AccountPin>> {
    if values.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut candidates = Vec::new();
    for account in claude::list_accounts().context("Cannot read saved Claude accounts")? {
        candidates.push((
            Kind::Claude,
            AccountPin {
                label: account.label.clone(),
                identity: account_pins::claude_identity(&account),
                record_id: account.record_id.clone(),
            },
            account.email,
        ));
    }
    for account in codex::list_accounts().context("Cannot read saved OpenAI accounts")? {
        let email = account
            .email
            .clone()
            .or_else(|| account.id_token.as_deref().and_then(codex::extract_email));
        candidates.push((
            Kind::OpenAi,
            AccountPin {
                label: account.label.clone(),
                identity: account_pins::openai_identity(&account),
                record_id: account.record_id.clone(),
            },
            email,
        ));
    }
    let mut pins = BTreeMap::new();
    for value in values {
        let value = value.trim();
        anyhow::ensure!(!value.is_empty(), "--account cannot be empty");
        let exact = candidates.iter().any(|(_, pin, _)| pin.label == value);
        let mut matches = candidates.iter().filter(|(_, pin, email)| {
            if exact {
                pin.label == value
            } else {
                email
                    .as_deref()
                    .is_some_and(|email| email.trim().eq_ignore_ascii_case(value))
            }
        });
        let (kind, pin, _) = matches.next().with_context(|| {
            format!("--account {value}: no saved Claude or OpenAI account has that label or email")
        })?;
        anyhow::ensure!(
            matches.next().is_none(),
            "--account {value} is ambiguous; use a unique saved account label"
        );
        let pin = match kind {
            Kind::Claude => account_pins::normalize_claude_pin(pin)?,
            Kind::OpenAi => account_pins::normalize_openai_pin(pin)?,
        };
        anyhow::ensure!(
            !pins.contains_key(kind.key()),
            "Use one --account per provider ({} was given twice)",
            kind.key()
        );
        pins.insert(kind.key().into(), pin);
    }
    Ok(pins)
}

/// Revalidate captured identities together before a window selection is changed.
pub fn normalize(requested: &BTreeMap<String, AccountPin>) -> Result<BTreeMap<String, AccountPin>> {
    let mut selected = BTreeMap::new();
    for (family, pin) in requested {
        let kind = Kind::from_key(family)
            .with_context(|| format!("Unknown startup account provider: {family}"))?;
        let pin = match kind {
            Kind::Claude => account_pins::normalize_claude_pin(pin)?,
            Kind::OpenAi => account_pins::normalize_openai_pin(pin)?,
        };
        anyhow::ensure!(
            !selected.contains_key(kind.key()),
            "Duplicate startup account provider"
        );
        selected.insert(kind.key().to_owned(), pin);
    }
    Ok(selected)
}

/// Capture a qualified model's account before startup can wait or labels can change.
pub fn capture_model(model: &str, pins: &mut BTreeMap<String, AccountPin>) -> Result<String> {
    let Some((prefix, model_id)) = model.split_once(':') else {
        return Ok(model.to_owned());
    };
    let Some(kind) = crate::provider::account_routes::oauth_account_family(prefix) else {
        return Ok(model.to_owned());
    };
    let Some(label) = jcode_provider_core::oauth_account_label(prefix) else {
        return Ok(model.to_owned());
    };
    let qualified = match kind {
        Kind::Claude => account_pins::claude_pin(label)?,
        Kind::OpenAi => account_pins::openai_pin(label)?,
    };
    if let Some(pin) = pins.get(kind.key()) {
        anyhow::ensure!(
            qualified == *pin || (pin.record_id.is_some() && qualified.record_id == pin.record_id),
            "The model's saved account conflicts with --account"
        );
    } else {
        pins.insert(kind.key().into(), qualified);
    }
    Ok(format!("{}-oauth:{model_id}", kind.key()))
}

#[cfg(test)]
#[path = "account_selector_tests.rs"]
mod tests;
