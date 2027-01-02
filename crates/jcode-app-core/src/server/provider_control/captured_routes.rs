use super::*;
use jcode_provider_core::{AccountPin, AccountProviderKind, RuntimeKey};

pub(in crate::server) fn capture_account(
    selection: &RouteSelection,
) -> anyhow::Result<Option<AccountPin>> {
    let Some(label) = selection.account_label() else {
        return Ok(None);
    };
    let kind = crate::provider::account_routes::oauth_account_family(&selection.api_method)
        .ok_or_else(|| anyhow::anyhow!("Saved account requires a native OAuth route"))?;
    let expected = match kind {
        AccountProviderKind::Claude => RuntimeKey::ClaudeOAuth,
        AccountProviderKind::OpenAi => RuntimeKey::OpenAIOAuth,
    };
    anyhow::ensure!(
        selection.runtime_key == expected,
        "Saved account route is inconsistent"
    );
    match kind {
        AccountProviderKind::Claude => crate::auth::account_pins::claude_pin(label),
        AccountProviderKind::OpenAi => crate::auth::account_pins::openai_pin(label),
    }
    .map(Some)
}

pub(in crate::server) fn capture_model(
    model: &str,
    inherited: Option<&std::collections::BTreeMap<String, AccountPin>>,
) -> anyhow::Result<Option<(RouteSelection, AccountPin)>> {
    let Some((method, model)) = model.trim().split_once(':') else {
        return Ok(None);
    };
    let Some((method, label)) = method.split_once('@') else {
        return Ok(None);
    };
    let method = method.to_ascii_lowercase();
    let Some(kind) = crate::provider::account_routes::oauth_account_family(&method) else {
        return Ok(None);
    };
    anyhow::ensure!(!label.trim().is_empty(), "Saved account label is empty");
    let selection = RouteSelection {
        model: model.into(),
        api_method: format!("{}-oauth@{label}", kind.key()),
        runtime_key: match kind {
            AccountProviderKind::Claude => RuntimeKey::ClaudeOAuth,
            AccountProviderKind::OpenAi => RuntimeKey::OpenAIOAuth,
        },
        provider_label: match kind {
            AccountProviderKind::Claude => "Claude",
            AccountProviderKind::OpenAi => "OpenAI",
        }
        .into(),
        detail: String::new(),
    };
    let pin = match inherited.and_then(|pins| pins.get(kind.key())) {
        Some(pin) if pin.label == label => pin.clone(),
        _ => capture_account(&selection)?
            .ok_or_else(|| anyhow::anyhow!("Invalid saved account selector"))?,
    };
    Ok(Some((selection, pin)))
}

pub(in crate::server) fn apply_model(
    agent: &mut Agent,
    model: &str,
    captured: Option<(RouteSelection, AccountPin)>,
) -> anyhow::Result<()> {
    match captured {
        Some((selection, pin)) => agent.set_account_route(&selection, &pin),
        None => agent.set_model(model),
    }
}
