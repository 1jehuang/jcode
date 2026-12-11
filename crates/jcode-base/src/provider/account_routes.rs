use crate::{provider::Provider, session::Session};
use anyhow::{Context, Result};

/// Select a native startup model with captured identity, never a label lookup after a wait.
pub fn startup_model_route(
    provider: &dyn Provider,
    model: &str,
    pins: &std::collections::BTreeMap<String, jcode_provider_core::AccountPin>,
) -> Result<Option<(super::RouteSelection, jcode_provider_core::AccountPin)>> {
    use jcode_provider_core::{AccountProviderKind as Kind, AuthMode, CredentialMode};
    let model = model.trim();
    let explicit = super::explicit_model_provider_prefix(model);
    let (kind, model_id, mode) = if let Some((target, prefix, bare)) = explicit {
        let Some(native) = jcode_provider_core::DualAuthProvider::from_active_provider(target)
        else {
            return Ok(None);
        };
        let kind = Kind::from_key(native.bare_model_prefix()).context("Unknown native provider")?;
        let mode = jcode_provider_core::AuthRoute::parse_explicit_credential_prefix(prefix)
            .map(|route| route.mode);
        (Some(kind), bare, mode)
    } else if model.contains(':') || model.contains('@') {
        return Ok(None);
    } else {
        (
            match super::models::provider_for_model(model) {
                Some(family) => Kind::from_key(family),
                None => Kind::from_key(provider.name()),
            },
            model,
            None,
        )
    };
    let Some(kind) = kind else { return Ok(None) };
    let Some(pin) = pins.get(kind.key()) else {
        return Ok(None);
    };
    if mode == Some(AuthMode::ApiKey)
        || (mode.is_none()
            && kind.matches_provider(provider.name())
            && provider.credential_mode() == CredentialMode::ApiKey)
    {
        return Ok(None);
    }
    anyhow::ensure!(!model_id.trim().is_empty(), "Model cannot be empty");
    let pin = match kind {
        Kind::Claude => crate::auth::account_pins::normalize_claude_pin(pin)?,
        Kind::OpenAi => crate::auth::account_pins::normalize_openai_pin(pin)?,
    };
    Ok(Some((
        super::RouteSelection {
            model: model_id.into(),
            api_method: format!("{}-oauth@{}", kind.key(), pin.label),
            runtime_key: match kind {
                Kind::Claude => jcode_provider_core::RuntimeKey::ClaudeOAuth,
                Kind::OpenAi => jcode_provider_core::RuntimeKey::OpenAIOAuth,
            },
            provider_label: kind.key().into(),
            detail: String::new(),
        },
        pin,
    )))
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AccountWindowState {
    pub pin: Option<jcode_provider_core::AccountPin>,
    pub label: Option<String>,
    pub default_label: Option<String>,
}

/// Host account metadata, without credential tokens or conversation content.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AccountWindowSnapshot {
    pub session_id: String,
    pub model: String,
    pub provider: String,
    pub credential: Option<jcode_provider_core::ResolvedCredential>,
    pub active_label: Option<String>,
    pub route_api_method: Option<String>,
    pub provider_key: Option<String>,
    pub accounts: std::collections::BTreeMap<String, AccountWindowState>,
}

pub fn account_window_snapshot(
    provider: &dyn Provider,
    session: &Session,
) -> AccountWindowSnapshot {
    use jcode_provider_core::AccountProviderKind as Kind;
    let mut accounts = std::collections::BTreeMap::new();
    for kind in Kind::ALL {
        let pin = session
            .account_pins
            .get(kind.key())
            .cloned()
            .or_else(|| provider.account_pin(kind));
        let selected = pin
            .as_ref()
            .map(|pin| match kind {
                Kind::Claude => crate::auth::account_pins::resolve_claude(pin),
                Kind::OpenAi => crate::auth::account_pins::resolve_openai(pin),
            })
            .transpose();
        let label = match selected {
            Ok(Some(label)) => Some(label),
            Ok(None) if kind.matches_provider(provider.name()) => {
                provider.serving_oauth_account_label()
            }
            Ok(None) => None,
            Err(error) => {
                crate::logging::debug(&format!(
                    "Window {} account is unavailable: {error:#}",
                    kind.key()
                ));
                None
            }
        };
        let stored_default = match kind {
            Kind::Claude => crate::auth::claude::default_account_label(),
            Kind::OpenAi => crate::auth::codex::default_account_label(),
        };
        let default_label = match stored_default {
            Ok(label) => label,
            Err(error) => {
                crate::logging::debug(&format!(
                    "Saved {} default is unavailable: {error:#}",
                    kind.key()
                ));
                None
            }
        };
        accounts.insert(
            kind.key().into(),
            AccountWindowState {
                pin,
                label,
                default_label,
            },
        );
    }
    let model = provider.model();
    let model = provider
        .explicit_provider_pin_for_current_model()
        .map(|pin| format!("{model}@{pin}"))
        .unwrap_or(model);
    let credential = provider.active_resolved_credential();
    let active_label = if credential == Some(jcode_provider_core::ResolvedCredential::Oauth) {
        Kind::from_key(provider.name())
            .and_then(|kind| accounts.get(kind.key()))
            .and_then(|account| account.label.clone())
    } else {
        None
    };
    AccountWindowSnapshot {
        session_id: session.id.clone(),
        model,
        provider: provider.display_name(),
        credential,
        active_label,
        route_api_method: session.route_api_method.clone(),
        provider_key: session.provider_key.clone(),
        accounts,
    }
}

/// A retained identity must still resolve before its label can authorize a switch.
pub fn resolve_serving_oauth_account(provider: &dyn Provider) -> Result<Option<String>> {
    let Some(pin) = provider.oauth_account_pin() else {
        return Ok(provider.serving_oauth_account_label());
    };
    let kind = jcode_provider_core::AccountProviderKind::from_key(provider.name())
        .context("Saved account provider is unknown")?;
    match kind {
        jcode_provider_core::AccountProviderKind::Claude => {
            crate::auth::account_pins::resolve_claude(&pin)
        }
        jcode_provider_core::AccountProviderKind::OpenAi => {
            crate::auth::account_pins::resolve_openai(&pin)
        }
    }
    .map(Some)
}

/// A retained pin alone does not mean this request uses subscription billing.
pub fn observed_oauth_account_route(provider: &dyn Provider) -> Option<(&'static str, String)> {
    if provider.active_resolved_credential() != Some(jcode_provider_core::ResolvedCredential::Oauth)
    {
        return None;
    }
    let method = match provider.name().to_ascii_lowercase().as_str() {
        "openai" => "openai-oauth",
        "claude" | "anthropic" => "claude-oauth",
        _ => return None,
    };
    Some((method, provider.oauth_account_label()?))
}

/// A default follower retains explicit billing without acquiring an account pin.
pub fn selected_native_credential_route(provider: &dyn Provider) -> Option<String> {
    use jcode_provider_core::{AccountProviderKind as Kind, CredentialMode};
    if let Some((method, label)) = observed_oauth_account_route(provider) {
        return Some(format!("{method}@{label}"));
    }
    let kind = Kind::from_key(provider.name())?;
    Some(match provider.credential_mode() {
        CredentialMode::OAuth => format!("{}-oauth", kind.key()),
        CredentialMode::ApiKey => match kind {
            Kind::Claude => "anthropic-api-key",
            Kind::OpenAi => "openai-api-key",
        }
        .into(),
        CredentialMode::Auto => return None,
    })
}

/// Capture identity only after an explicit route selection has succeeded.
pub fn record_account_pin(provider: &dyn Provider, session: &mut Session) {
    let Some(mut pin) = provider.oauth_account_pin() else {
        return;
    };
    let Some(route) = session.route_api_method.clone() else {
        return;
    };
    let (method, label) = match route.split_once('@') {
        Some((method, label)) => (method, label.to_owned()),
        None if provider.active_resolved_credential()
            == Some(jcode_provider_core::ResolvedCredential::Oauth) =>
        {
            let Some(label) = provider.oauth_account_label() else {
                return;
            };
            (route.as_str(), label)
        }
        None => return,
    };
    if pin.label != label && provider.oauth_account_label().as_deref() != Some(label.as_str()) {
        return;
    }
    let key = match method {
        "claude-oauth" => "claude",
        "openai-oauth" => "openai",
        _ => return,
    };
    session.route_api_method = Some(format!("{method}@{label}"));
    pin.label = label;
    session.account_pins.insert(key.into(), pin);
}

/// Resolve a restored label through its historical identity before selecting a runtime.
pub fn restore_account_pin_route(session: &mut Session) -> Result<()> {
    let Some(route) = session.route_api_method.clone() else {
        return Ok(());
    };
    let Some((method, label)) = route.split_once('@') else {
        return Ok(());
    };
    let (key, resolve): (&str, fn(&jcode_provider_core::AccountPin) -> Result<String>) =
        match method {
            "claude-oauth" => ("claude", crate::auth::account_pins::resolve_claude),
            "openai-oauth" => ("openai", crate::auth::account_pins::resolve_openai),
            _ => return Ok(()),
        };
    let Some(pin) = session.account_pins.get_mut(key) else {
        return Ok(());
    };
    anyhow::ensure!(
        pin.label == label,
        "Saved account route disagrees with its identity pin"
    );
    let resolved = resolve(pin)?;
    if resolved != label {
        session.route_api_method = Some(format!("{method}@{resolved}"));
        if session.provider_key.as_deref() == Some(&route) {
            session.provider_key = session.route_api_method.clone();
        }
        if let Some(model) = session.model.as_mut()
            && let Some(suffix) = model.strip_prefix(&format!("{route}:"))
        {
            *model = format!("{method}@{resolved}:{suffix}");
        }
        pin.label = resolved;
    }
    Ok(())
}

pub fn oauth_account_family(method: &str) -> Option<jcode_provider_core::AccountProviderKind> {
    match jcode_provider_core::ModelRouteApiMethod::parse(method) {
        jcode_provider_core::ModelRouteApiMethod::ClaudeOAuth => {
            Some(jcode_provider_core::AccountProviderKind::Claude)
        }
        jcode_provider_core::ModelRouteApiMethod::OpenAIOAuth => {
            Some(jcode_provider_core::AccountProviderKind::OpenAi)
        }
        _ => None,
    }
}

/// Generic choices retain historical pins; an explicit account replaces its own family.
pub fn prepare_account_selection(provider: &dyn Provider, session: &Session, selection: &str) {
    let method = selection
        .split_once(':')
        .map_or(selection, |(method, _)| method);
    let except = method
        .contains('@')
        .then(|| oauth_account_family(method))
        .flatten();
    retain_session_account_pins(provider, session, except);
}

/// Retain inactive-family identity without changing the active route or validating unused grants.
pub fn retain_session_account_pins(
    provider: &dyn Provider,
    session: &Session,
    except: Option<jcode_provider_core::AccountProviderKind>,
) {
    for (family, pin) in &session.account_pins {
        let Some(kind) = jcode_provider_core::AccountProviderKind::from_key(family) else {
            continue;
        };
        if Some(kind) == except {
            continue;
        }
        if let Err(error) = provider.restore_account_pin(kind, pin) {
            crate::logging::debug(&format!(
                "{} account restoration deferred until its runtime is available: {error:#}",
                kind.key()
            ));
        }
    }
}

/// Remove only this window's pin; API and inactive-family conversations stay intact.
pub fn unpin_account(
    provider: &dyn Provider,
    session: &mut Session,
    kind: jcode_provider_core::AccountProviderKind,
) -> Result<bool> {
    let active = kind.matches_provider(provider.name());
    let has_selection =
        provider.account_pin(kind).is_some() || session.account_pins.contains_key(kind.key());
    if !has_selection
        && (!active || provider.oauth_account_scope() != jcode_provider_core::AccountScope::Legacy)
    {
        return Ok(false);
    }
    let active_oauth = active
        && provider.credential_mode() != jcode_provider_core::CredentialMode::ApiKey
        && provider.active_resolved_credential()
            != Some(jcode_provider_core::ResolvedCredential::ApiKey);
    provider.set_account_pin(kind, None)?;
    session.account_pins.remove(kind.key());
    let method = match kind {
        jcode_provider_core::AccountProviderKind::Claude => "claude-oauth",
        jcode_provider_core::AccountProviderKind::OpenAi => "openai-oauth",
    };
    if active_oauth
        && let Some(old) = session.route_api_method.clone()
        && old.starts_with(&format!("{method}@"))
    {
        session.route_api_method = Some(method.into());
        if session.provider_key.as_deref() == Some(old.as_str()) {
            session.provider_key = Some(method.into());
        }
        if let Some(model) = session.model.as_mut()
            && let Some(suffix) = model.strip_prefix(&format!("{old}:"))
        {
            *model = format!("{method}:{suffix}");
        }
    }
    Ok(active_oauth)
}

pub fn apply_restored_account_pin(provider: &dyn Provider, session: &mut Session) -> Result<()> {
    retain_session_account_pins(provider, session, None);
    let Some(method) = session.route_api_method.as_deref() else {
        return Ok(());
    };
    let key = if method.starts_with("claude-oauth@") {
        "claude"
    } else if method.starts_with("openai-oauth@") {
        "openai"
    } else {
        return Ok(());
    };
    if let Some(pin) = session.account_pins.get(key) {
        provider.set_oauth_account_pin(pin)?;
        record_account_pin(provider, session);
    }
    Ok(())
}

pub fn ensure_account_identity(provider: &dyn Provider, session: &Session) -> Result<bool> {
    let Some(route) = session.route_api_method.as_deref() else {
        return Ok(false);
    };
    let key = if route.starts_with("claude-oauth@") {
        "claude"
    } else if route.starts_with("openai-oauth@") {
        "openai"
    } else {
        return Ok(false);
    };
    if let Some(expected) = session.account_pins.get(key) {
        let actual = provider.oauth_account_pin().context(
            "Saved account identity could not be restored; select an account before sending",
        )?;
        anyhow::ensure!(
            actual.identity == expected.identity
                || expected
                    .record_id
                    .as_ref()
                    .is_some_and(|record_id| actual.record_id.as_ref() == Some(record_id)),
            "Saved account identity changed; select an account before sending"
        );
        let label = if key == "claude" {
            crate::auth::account_pins::resolve_claude(expected)?
        } else {
            crate::auth::account_pins::resolve_openai(expected)?
        };
        anyhow::ensure!(
            provider.oauth_account_label().as_deref() == Some(label.as_str()),
            "Saved account identity is bound to another route"
        );
        return Ok(true);
    }
    Ok(false)
}

/// Follow a rename only for the same stored identity; other account/model choices stay intact.
pub fn follow_account_rename(
    provider: &dyn Provider,
    session: &mut Session,
    family: &str,
    old_label: &str,
    renamed: &jcode_provider_core::AccountPin,
) -> Result<()> {
    let resolve = match family {
        "claude" => crate::auth::account_pins::resolve_claude,
        "openai" => crate::auth::account_pins::resolve_openai,
        _ => anyhow::bail!("Provider does not support saved account rename"),
    };
    let follows = match session.account_pins.get(family) {
        Some(pin) => matches!(resolve(pin), Ok(label) if label == renamed.label),
        None => {
            let same_family = match provider.name().to_ascii_lowercase().as_str() {
                "claude" | "anthropic" => family == "claude",
                "openai" => family == "openai",
                _ => false,
            };
            same_family
                && provider.oauth_account_pin().is_some_and(|held| {
                    renamed.record_id.is_some() && held.record_id == renamed.record_id
                })
        }
    };
    if !follows {
        return Ok(());
    }
    let method = if family == "claude" {
        "claude-oauth"
    } else {
        "openai-oauth"
    };
    if session.route_api_method.as_deref() == Some(format!("{method}@{old_label}").as_str()) {
        let mut previous = renamed.clone();
        previous.label = old_label.to_owned();
        session.account_pins.insert(family.into(), previous);
        restore_account_pin_route(session)?;
    }
    session.account_pins.insert(family.into(), renamed.clone());
    Ok(())
}

#[cfg(test)]
#[path = "account_route_tests.rs"]
mod tests;
