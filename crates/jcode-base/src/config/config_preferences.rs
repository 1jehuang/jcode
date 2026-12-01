//! Purpose: Persist individual provider, model effort, update channel and display preferences while preserving unrelated raw TOML.
//! Invariants: Each preference update owns a strict writer transaction and never persists transient environment overrides.
//! Outbound module/file tree:
//! crates/jcode-base/src/config/config_preferences.rs
//! ├── crates/jcode-base/src/auth/account_pool.rs
//! ├── crates/jcode-base/src/auth/copilot.rs
//! ├── crates/jcode-base/src/config.rs
//! ├── crates/jcode-base/src/config/config_file.rs
//! ├── crates/jcode-base/src/config/config_transaction.rs
//! ├── crates/jcode-base/src/logging.rs
//! ├── external: anyhow [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/config/config_preferences.rs
//! ├── crates/jcode-base/src/config/config_file.rs
//! ├── crates/jcode-base/src/config/config_preference_tests.rs
//! └── crates/jcode-base/src/config/role_transaction_tests.rs
use super::*;

impl Config {
    pub fn set_update_channel(channel: UpdateChannel) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        cfg.features.update_channel = channel;
        cfg.save()
    }

    pub fn set_named_provider_model_reasoning_effort(
        profile: &str,
        model: &str,
        value: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        let provider = cfg
            .providers
            .iter_mut()
            .find(|(id, _)| id.eq_ignore_ascii_case(profile))
            .map(|(_, provider)| provider)
            .ok_or_else(|| {
                anyhow::anyhow!("Named provider profile `{profile}` is not in the config file")
            })?;
        anyhow::ensure!(
            provider.provider_type == NamedProviderType::OpenAiCompatible,
            "Named provider profile `{profile}` does not support OpenAI-compatible reasoning efforts"
        );
        let model = model.trim();
        anyhow::ensure!(!model.is_empty(), "Model must not be empty");
        match provider
            .models
            .iter_mut()
            .find(|entry| entry.id.trim().eq_ignore_ascii_case(model))
        {
            Some(entry) => entry.reasoning_effort = value.map(str::to_string),
            None if value.is_some() => provider.models.push(NamedProviderModelConfig {
                id: model.to_string(),
                reasoning_effort: value.map(str::to_string),
                ..Default::default()
            }),
            None => {}
        }
        cfg.save()
    }

    pub fn set_anthropic_cache_ttl_1h(enabled: bool) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        cfg.provider.anthropic_cache_ttl_1h = enabled;
        cfg.save()
    }

    pub fn set_copilot_premium(mode: Option<&str>) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        cfg.provider.copilot_premium = mode.map(str::to_string);
        cfg.save()?;
        crate::logging::info(&format!(
            "Saved copilot_premium to config: {}",
            mode.unwrap_or("(none)")
        ));
        Ok(())
    }

    pub fn set_copilot_enterprise_url(host: Option<&str>) -> anyhow::Result<()> {
        let endpoints = crate::auth::copilot::CopilotEndpoints::from_enterprise_url(host)?;
        let mut cfg = Self::load_for_update()?;
        cfg.provider.copilot_enterprise_url =
            (endpoints.host != "github.com").then_some(endpoints.host);
        cfg.save()
    }

    pub fn set_default_model(model: Option<&str>, provider: Option<&str>) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        cfg.provider.default_model = model.map(str::to_string);
        cfg.provider.default_provider = provider.map(str::to_string);
        cfg.save()?;
        crate::logging::info(&format!(
            "Saved default model: {}, provider: {}",
            model.unwrap_or("(none)"),
            provider.unwrap_or("(auto)")
        ));
        sync_account_order(provider);
        Ok(())
    }

    pub fn set_default_provider(provider: Option<&str>) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        cfg.provider.default_provider = provider.map(str::to_string);
        cfg.save()?;
        sync_account_order(provider);
        Ok(())
    }

    pub fn set_default_model_only(model: Option<&str>) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        cfg.provider.default_model = model.map(str::to_string);
        cfg.save()
    }

    pub fn set_openai_reasoning_effort(value: Option<&str>) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        cfg.provider.openai_reasoning_effort = value.map(str::to_string);
        cfg.save()?;
        crate::logging::info(&format!(
            "Saved openai_reasoning_effort to config: {}",
            value.unwrap_or("(none)")
        ));
        Ok(())
    }

    pub fn set_anthropic_reasoning_effort(value: Option<&str>) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        cfg.provider.anthropic_reasoning_effort = value.map(str::to_string);
        cfg.save()?;
        crate::logging::info(&format!(
            "Saved anthropic_reasoning_effort to config: {}",
            value.unwrap_or("(none)")
        ));
        Ok(())
    }

    pub fn set_openai_transport(value: Option<&str>) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        cfg.provider.openai_transport = value.map(str::to_string);
        cfg.save()?;
        crate::logging::info(&format!(
            "Saved openai_transport to config: {}",
            value.unwrap_or("(none)")
        ));
        Ok(())
    }

    pub fn set_openai_service_tier(value: Option<&str>) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        cfg.provider.openai_service_tier = value.map(str::to_string);
        cfg.save()?;
        crate::logging::info(&format!(
            "Saved openai_service_tier to config: {}",
            value.unwrap_or("(none)")
        ));
        Ok(())
    }

    pub fn set_claude_account_native(
        label: &str,
        native: bool,
        new_label: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        let accounts = &mut cfg.provider.claude_code.native_accounts;
        let was = accounts.iter().any(|item| item.trim() == label.trim());
        accounts.retain(|item| item.trim() != label.trim());
        if native || (was && new_label.is_some()) {
            accounts.push(new_label.unwrap_or(label).trim().to_string());
        }
        cfg.save()
    }

    pub fn set_display_centered(centered: bool) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        cfg.display.centered = centered;
        cfg.save()?;
        crate::logging::info(&format!("Saved display.centered to config: {centered}"));
        Ok(())
    }

    pub fn set_reasoning_display(mode: ReasoningDisplayMode) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        cfg.display.set_reasoning_display(mode);
        cfg.save()?;
        crate::logging::info(&format!(
            "Saved display.reasoning_display to config: {}",
            mode.label()
        ));
        Ok(())
    }

    pub fn set_compact_notifications(compact: bool) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        cfg.display.compact_notifications = compact;
        cfg.save()?;
        crate::logging::info(&format!(
            "Saved display.compact_notifications to config: {compact}"
        ));
        Ok(())
    }

    pub fn set_pin_todos(pin: bool) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        cfg.display.pin_todos = pin;
        cfg.save()?;
        crate::logging::info(&format!("Saved display.pin_todos to config: {pin}"));
        Ok(())
    }

    pub fn set_show_agentgrep_output(show: bool) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        cfg.display.show_agentgrep_output = show;
        cfg.save()?;
        crate::logging::info(&format!(
            "Saved display.show_agentgrep_output to config: {show}"
        ));
        Ok(())
    }

    pub fn set_latex_rendering(mode: LatexRenderingMode) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        cfg.display.latex_rendering = mode;
        cfg.save()?;
        crate::logging::info(&format!(
            "Saved display.latex_rendering to config: {}",
            mode.as_str()
        ));
        Ok(())
    }

    pub fn set_tool_call_details(show: bool) -> anyhow::Result<()> {
        let mut cfg = Self::load_for_update()?;
        cfg.display.tool_call_details = show;
        cfg.save()?;
        crate::logging::info(&format!(
            "Saved display.tool_call_details to config: {show}"
        ));
        Ok(())
    }
}

fn sync_account_order(provider: Option<&str>) {
    if let Some(route) = provider
        && let Err(error) = crate::auth::account_pool::sync_order_with_default_route(route)
    {
        crate::logging::error(&format!("Could not sync account order: {error}"));
    }
}
