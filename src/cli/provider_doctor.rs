//! `jcode provider-doctor` command: a user-facing strict provider/model diagnostic.

use std::io::IsTerminal;

use anyhow::{Context, Result, anyhow};

use crate::live_tests::LiveVerificationStageStatus;
use jcode_provider_doctor::{
    DoctorReport, DoctorTier, NativeProviderKind, native_doctor_supports_provider,
    run_antigravity_native_e2e, run_claude_native_e2e, run_generic_native_e2e, run_provider_e2e,
};

pub async fn run_provider_doctor_command(
    provider: &str,
    model: Option<&str>,
    tier: &str,
    emit_json: bool,
) -> Result<()> {
    let tier: DoctorTier = tier
        .parse()
        .map_err(|message: String| anyhow!("{message}"))?;

    // Native-runtime providers cannot be driven by the OpenAI-compatible doctor;
    // route them to their native drivers, which exercise the production runtime.
    // Claude and Antigravity keep bespoke drivers (unusual credential/catalog
    // stories); everything else flows through the generic native driver.
    if native_doctor_supports_provider(provider) {
        let normalized = crate::auth::lifecycle::normalized_auth_provider_id(Some(provider));
        let report = match normalized {
            Some("claude") => run_claude_native_e2e(provider, model, tier).await?,
            Some("antigravity") => run_antigravity_native_e2e(provider, model, tier).await?,
            Some(other) => {
                let kind = NativeProviderKind::from_normalized(other)
                    .ok_or_else(|| anyhow!("`{provider}` has no native provider-doctor driver"))?;
                run_generic_native_e2e(kind, model, tier).await?
            }
            None => anyhow::bail!("`{provider}` has no native provider-doctor driver"),
        };
        emit_report(&report, emit_json);
        return if report.tier_passed {
            Ok(())
        } else {
            anyhow::bail!("provider-doctor: one or more checks failed for {provider}")
        };
    }

    let resolved = match crate::provider_catalog::resolve_doctor_openai_compatible_profile(provider)
    {
        Some(resolved) => resolved,
        None => {
            if crate::config::config()
                .providers
                .get(provider)
                .is_some_and(|profile| {
                    matches!(
                        profile.provider_type,
                        crate::config::NamedProviderType::AnthropicCompatible
                    )
                })
            {
                anyhow::bail!(
                    "`{provider}` is an Anthropic-compatible named profile; \
                     provider-doctor currently diagnoses OpenAI-compatible profiles only"
                );
            }
            return Err(anyhow!(
                "`{provider}` is not a known OpenAI-compatible provider or configured \
                 [providers.{provider}] profile. Run `jcode provider-test-coverage` to see \
                 provider ids, or check your spelling."
            ));
        }
    };

    // Resolve the API key when the tier and profile need one.
    let api_key = if tier.requires_api_key() && resolved.requires_api_key {
        let key = crate::provider_catalog::load_doctor_openai_compatible_api_key(provider, &resolved)
            .with_context(|| {
                let source = if resolved.env_file.trim().is_empty() {
                    format!("env `{}`", resolved.api_key_env)
                } else {
                    format!("env `{}` and `{}`", resolved.api_key_env, resolved.env_file)
                };
                format!(
                    "no API key found for `{provider}` (looked in {source}). \
                     Run `jcode login --provider {provider}`, or use `--tier offline` to check wiring only."
                )
            })?;
        Some(key)
    } else {
        None
    };

    let report = run_provider_e2e(resolved, api_key.as_deref(), model, tier).await?;

    emit_report(&report, emit_json);

    // Non-zero exit when the chosen tier did not fully pass, so scripts/CI can gate on it.
    if report.tier_passed {
        Ok(())
    } else {
        anyhow::bail!("provider-doctor: one or more checks failed for {provider}")
    }
}

fn emit_report(report: &DoctorReport, emit_json: bool) {
    if emit_json {
        println!("{}", report_to_json(report));
    } else {
        let colorize = std::io::stdout().is_terminal()
            && jcode_env::var_os("NO_COLOR").is_none()
            && jcode_env::var_os("JCODE_NO_COLOR").is_none();
        print!("{}", format_report(report, colorize));
    }
}

fn status_symbol(status: LiveVerificationStageStatus) -> &'static str {
    match status {
        LiveVerificationStageStatus::Passed => "PASS",
        LiveVerificationStageStatus::Failed => "FAIL",
        LiveVerificationStageStatus::Blocked => "BLOCK",
        LiveVerificationStageStatus::Skipped => "skip",
        LiveVerificationStageStatus::NotRun => "----",
    }
}

fn status_color(status: LiveVerificationStageStatus) -> &'static str {
    match status {
        LiveVerificationStageStatus::Passed => "32", // green
        LiveVerificationStageStatus::Failed | LiveVerificationStageStatus::Blocked => "31", // red
        LiveVerificationStageStatus::Skipped => "90", // dim
        LiveVerificationStageStatus::NotRun => "90",
    }
}

fn format_report(report: &DoctorReport, colorize: bool) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Provider doctor: {} / {}\n",
        report.provider_label,
        if report.model.is_empty() {
            "<no model>"
        } else {
            &report.model
        }
    ));
    out.push_str(&format!("Tier: {} ", report.tier.as_str()));
    out.push_str(match report.tier {
        DoctorTier::Offline => "(no API key, no spend: validates jcode wiring only)\n",
        DoctorTier::Catalog => "(API key, ~no spend: adds live catalog fetch)\n",
        DoctorTier::Full => "(API key, spends balance: chat + streaming + tools)\n",
    });
    out.push_str(
        "Each line is one strict checkpoint. PASS/FAIL exercise it; skip means the\n\
         current tier does not run it (use --tier full for the API-dependent ones).\n\n",
    );

    for check in &report.checks {
        let symbol = status_symbol(check.status);
        let line = format!("  [{symbol:>5}] {:<38} {}\n", check.label, check.detail);
        if colorize {
            let color = status_color(check.status);
            out.push_str(&format!("\x1b[{color}m{line}\x1b[0m"));
        } else {
            out.push_str(&line);
        }
    }

    out.push('\n');
    if report.tier.spends_balance() {
        out.push_str(&format!(
            "Spend this run: {}\n",
            report.spend.human_summary()
        ));
    }
    if report.strict_passed {
        out.push_str("Verdict: READY. Every strict checkpoint passed for this provider/model.\n");
    } else if report.tier_passed {
        out.push_str(&format!(
            "Verdict: tier `{}` passed. Run `--tier full` to confirm full readiness (spends balance).\n",
            report.tier.as_str()
        ));
    } else if let Some(failure) = report.first_failure() {
        out.push_str(&format!(
            "Verdict: FAILED at `{}`.\n  Reason: {}\n",
            failure.label, failure.detail
        ));
        out.push_str(&next_step_hint(failure.checkpoint));
    } else {
        out.push_str("Verdict: FAILED.\n");
    }
    out
}

fn next_step_hint(checkpoint: &str) -> String {
    use crate::live_tests::checkpoints as cp;
    let hint = match checkpoint {
        cp::AUTH_CREDENTIAL_LOADED => {
            "  Next: run `jcode login --provider <provider>` to store a working credential."
        }
        cp::MODEL_CATALOG_LIVE_ENDPOINT => {
            "  Next: the live /models call failed. Check the key, network, and provider status."
        }
        cp::CATALOG_HOT_RELOAD_CURRENT_SESSION
        | cp::PICKER_LIVE_MODELS
        | cp::PICKER_FALLBACK_LABELING
        | cp::MODEL_SWITCH_ROUTE => {
            "  Next: this is a jcode-side routing/picker bug for this provider. \
             Please file an issue with this output."
        }
        cp::NON_STREAMING_CHAT_COMPLETION | cp::STREAMING_CHAT_COMPLETION => {
            "  Next: the model did not return a usable completion. Try another model from the catalog."
        }
        cp::TOOL_CALL_PARSE
        | cp::TOOL_EXECUTION_LOOP
        | cp::TOOL_RESULT_FOLLOWUP
        | cp::REAL_JCODE_TOOL_SMOKE => {
            "  Next: this model did not produce a valid tool call. It may not support tools well."
        }
        _ => "",
    };
    if hint.is_empty() {
        String::new()
    } else {
        format!("{hint}\n")
    }
}

fn report_to_json(report: &DoctorReport) -> String {
    let checks: Vec<serde_json::Value> = report
        .checks
        .iter()
        .map(|check| {
            serde_json::json!({
                "checkpoint": check.checkpoint,
                "label": check.label,
                "status": status_symbol(check.status).to_ascii_lowercase(),
                "detail": check.detail,
            })
        })
        .collect();
    serde_json::to_string_pretty(&serde_json::json!({
        "provider_id": report.provider_id,
        "provider_label": report.provider_label,
        "model": report.model,
        "tier": report.tier.as_str(),
        "tier_passed": report.tier_passed,
        "strict_passed": report.strict_passed,
        "spend": report.spend.to_json(),
        "checks": checks,
    }))
    .unwrap_or_else(|_| "{}".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn named_openai_compatible_profile_runs_offline_doctor() {
        let _guard = crate::storage::lock_test_env();
        let home = tempfile::tempdir().expect("temp home");
        crate::env::set_var("JCODE_HOME", home.path());
        std::fs::write(
            home.path().join("config.toml"),
            r#"
[providers.mlx-serve]
provider_type = "openai-compatible"
base_url = "http://127.0.0.1:8080/v1"
auth = "none"
default_model = "qwen3-coder"
"#,
        )
        .expect("write config");
        crate::config::invalidate_config_cache();

        let result = run_provider_doctor_command("mlx-serve", None, "offline", true).await;
        assert!(result.is_ok(), "offline doctor failed: {result:?}");

        crate::config::invalidate_config_cache();
        crate::env::remove_var("JCODE_HOME");
    }

    #[tokio::test]
    async fn anthropic_compatible_named_profile_reports_unsupported() {
        let _guard = crate::storage::lock_test_env();
        let home = tempfile::tempdir().expect("temp home");
        crate::env::set_var("JCODE_HOME", home.path());
        std::fs::write(
            home.path().join("config.toml"),
            r#"
[providers.claude-proxy]
provider_type = "anthropic-compatible"
base_url = "https://anthropic.example.com"
"#,
        )
        .expect("write config");
        crate::config::invalidate_config_cache();

        let error = run_provider_doctor_command("claude-proxy", None, "offline", true)
            .await
            .expect_err("Anthropic-compatible profiles are not supported yet");
        assert!(
            error.to_string().contains("Anthropic-compatible"),
            "unexpected error: {error}"
        );

        crate::config::invalidate_config_cache();
        crate::env::remove_var("JCODE_HOME");
    }
}
