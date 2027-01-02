fn generic_credential_paths_for_provider(
    provider: crate::provider_catalog::LoginProviderDescriptor,
) -> Vec<String> {
    let Ok(config_dir) = crate::storage::app_config_dir() else {
        return Vec::new();
    };

    match provider.target {
        crate::provider_catalog::LoginProviderTarget::Jcode => {
            vec![config_dir.join(crate::subscription_catalog::JCODE_ENV_FILE)]
        }
        crate::provider_catalog::LoginProviderTarget::OpenRouter => {
            vec![config_dir.join("openrouter.env")]
        }
        crate::provider_catalog::LoginProviderTarget::OpenAiApiKey => {
            vec![config_dir.join("openai.env")]
        }
        crate::provider_catalog::LoginProviderTarget::Azure => {
            vec![config_dir.join(crate::auth::azure::ENV_FILE)]
        }
        crate::provider_catalog::LoginProviderTarget::Bedrock => {
            vec![config_dir.join(crate::provider::bedrock::ENV_FILE)]
        }
        crate::provider_catalog::LoginProviderTarget::OpenAiCompatible(profile) => {
            // When a named config profile is active (selected via
            // `--provider-profile`), its credentials come from the profile's
            // configured `api_key_env`/`env_file`, not the built-in
            // `openai-compatible.env`. Report that path so the audit is accurate
            // (#402).
            if let Some((_key_env, env_file)) =
                crate::provider_catalog::active_named_provider_profile_credential_source()
            {
                vec![config_dir.join(env_file)]
            } else {
                let resolved = crate::provider_catalog::resolve_openai_compatible_profile(profile);
                vec![config_dir.join(resolved.env_file)]
            }
        }
        _ => Vec::new(),
    }
    .into_iter()
    .map(|path| path.display().to_string())
    .collect()
}

fn auth_state_label(state: crate::auth::AuthState) -> &'static str {
    match state {
        crate::auth::AuthState::Available => "available",
        crate::auth::AuthState::Expired => "expired",
        crate::auth::AuthState::NotConfigured => "not_configured",
    }
}

/// Name the probe target the way the user selected it.
///
/// Named profiles run on the generic openai-compatible runtime, so the builtin
/// descriptor's display name describes the slot rather than the profile. Saying
/// "openai-compatible" for a profile the user named explicitly is what made
/// #712 so hard to diagnose.
fn probe_display_name(provider: crate::provider_catalog::LoginProviderDescriptor) -> String {
    if let Ok(profile) = jcode_env::var("JCODE_NAMED_PROVIDER_PROFILE")
        && !profile.trim().is_empty()
        && provider.id == "openai-compatible"
    {
        return profile.trim().to_string();
    }
    provider.display_name.to_string()
}

fn probe_generic_provider_auth(
    provider: crate::provider_catalog::LoginProviderDescriptor,
    report: &mut AuthTestProviderReport,
) {
    // Keep generic provider probes provider-local. A DeepSeek/Z.AI/OpenRouter
    // auth-test should never be delayed or wedged by an unrelated Cursor/Gemini
    // external auth probe.
    let status = crate::auth::AuthStatus::check_fast();
    let assessment = status.assessment_for_provider(provider);
    report.push_step(
        "credential_probe",
        assessment.is_available(),
        format!(
            "{} auth status is {} ({}).",
            probe_display_name(provider),
            auth_state_label(assessment.state),
            assessment.method_detail,
        ),
    );
    report.push_step(
        "refresh_probe",
        true,
        "Skipped: provider does not expose a dedicated refresh probe in jcode today.".to_string(),
    );
}

async fn probe_claude_auth(report: &mut AuthTestProviderReport) {
    if let Some((creds, source)) = push_result_step(
        report,
        "credential_probe",
        crate::auth::claude::load_credentials_with_source(),
        |(creds, _)| {
            format!(
                "Loaded Claude credentials (expires_at={}).",
                creds.expires_at
            )
        },
    ) {
        if creds.refresh_token.trim().is_empty() {
            report.push_step(
                "refresh_probe",
                true,
                "Not available for access-only Claude credentials; provider and tool request checks still validate this login.",
            );
            return;
        }
        push_result_step(
            report,
            "refresh_probe",
            crate::auth::oauth::refresh_claude_tokens_from_source(&creds.refresh_token, &source).await,
            |tokens| {
                format!(
                    "Claude token refresh succeeded (new_expires_at={}).",
                    tokens.expires_at
                )
            },
        );
    }
}

async fn probe_openai_auth(report: &mut AuthTestProviderReport) {
    if let Some(creds) = push_result_step(
        report,
        "credential_probe",
        crate::auth::codex::load_credentials(),
        |creds| {
            if creds.refresh_token.trim().is_empty() {
                "Loaded OpenAI API key credentials (no refresh token present).".to_string()
            } else {
                format!(
                    "Loaded OpenAI OAuth credentials (expires_at={:?}).",
                    creds.expires_at
                )
            }
        },
    ) {
        if creds.refresh_token.trim().is_empty() {
            report.push_step(
                "refresh_probe",
                true,
                "Skipped: OpenAI is using API key auth, not OAuth.",
            );
        } else {
            push_result_step(
                report,
                "refresh_probe",
                crate::auth::oauth::refresh_openai_tokens(&creds.refresh_token).await,
                |tokens| {
                    format!(
                        "OpenAI token refresh succeeded (new_expires_at={}).",
                        tokens.expires_at
                    )
                },
            );
        }
    }
}

async fn probe_gemini_auth(report: &mut AuthTestProviderReport) {
    // Prefer the official Gemini Developer API key when configured: it is a
    // static credential (no refresh handshake) pointed at
    // generativelanguage.googleapis.com, so we only assert that it loads.
    if crate::auth::gemini::uses_api_key() {
        let detail = match crate::auth::gemini::api_key() {
            Some(_) => "Loaded Gemini Developer API key (generativelanguage.googleapis.com).",
            None => "Gemini Developer API key reported present but failed to load.",
        };
        report.push_step("credential_probe", true, detail);
        return;
    }

    if push_result_step(
        report,
        "credential_probe",
        crate::auth::gemini::load_tokens(),
        |tokens| {
            format!(
                "Loaded Gemini tokens{} (expires_at={}).",
                auth_email_suffix(tokens.email.as_deref()),
                tokens.expires_at
            )
        },
    )
    .is_some()
    {
        push_result_step(
            report,
            "refresh_probe",
            crate::auth::gemini::load_or_refresh_tokens().await,
            |tokens| {
                format!(
                    "Gemini token load/refresh succeeded (expires_at={}).",
                    tokens.expires_at
                )
            },
        );
    }
}

async fn probe_antigravity_auth(report: &mut AuthTestProviderReport) {
    let path = crate::auth::antigravity::official_cli_path();
    report.push_step("official_cli_probe", path.is_some(), match path {
        Some(path) => format!("Official Antigravity CLI found: {}. Authentication is managed by `agy acp --login`; no private API probe was performed.", path.display()),
        None => "Install the official `agy` CLI or set JCODE_ANTIGRAVITY_CLI, then run `agy acp --login`.".to_string(),
    });
}

async fn probe_google_auth(report: &mut AuthTestProviderReport) {
    let creds_result = crate::auth::google::load_credentials();
    let tokens_result = crate::auth::google::load_tokens();
    match (creds_result, tokens_result) {
        (Ok(creds), Ok(tokens)) => {
            report.push_step(
                "credential_probe",
                true,
                format!(
                    "Loaded Google credentials (client_id={}...) and Gmail tokens{}.",
                    &creds.client_id[..20.min(creds.client_id.len())],
                    auth_email_suffix(tokens.email.as_deref())
                ),
            );
            match crate::auth::google::get_valid_token().await {
                Ok(_) => report.push_step(
                    "refresh_probe",
                    true,
                    "Google/Gmail token load/refresh succeeded.".to_string(),
                ),
                Err(err) => report.push_step("refresh_probe", false, err.to_string()),
            }
        }
        (Err(err), _) => report.push_step("credential_probe", false, err.to_string()),
        (_, Err(err)) => report.push_step("credential_probe", false, err.to_string()),
    }
}

async fn probe_copilot_auth(report: &mut AuthTestProviderReport) {
    if let Some(token) = push_result_step(
        report,
        "credential_probe",
        crate::auth::copilot::load_github_token(),
        |token| {
            format!(
                "Loaded GitHub OAuth token for Copilot ({} chars).",
                token.len()
            )
        },
    ) {
        let client = crate::provider::shared_http_client();
        push_result_step(
            report,
            "refresh_probe",
            crate::auth::copilot::exchange_github_token(&client, &token).await,
            |api_token| {
                format!(
                    "Exchanged GitHub token for Copilot API token (expires_at={}).",
                    api_token.expires_at
                )
            },
        );
    }
}

async fn probe_cursor_auth(report: &mut AuthTestProviderReport) {
    let has_api_key = crate::auth::cursor::has_cursor_api_key();
    let has_auth_file = crate::auth::cursor::has_cursor_auth_file_token();
    let has_vscdb = crate::auth::cursor::has_cursor_vscdb_token();
    let ok = has_api_key || has_auth_file || has_vscdb;
    report.push_step(
        "credential_probe",
        ok,
        format!(
            "Cursor native auth sources: api_key={}, auth_json={}, vscdb_token={}",
            has_api_key, has_auth_file, has_vscdb
        ),
    );
    report.push_step(
        "refresh_probe",
        true,
        "Skipped: Cursor provider does not expose a native refresh-token probe in jcode today."
            .to_string(),
    );
}

#[cfg(test)]
mod claude_access_only_tests {
    use super::*;

    struct RestoreEnv(Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            for (key, value) in self.0.drain(..) {
                match value {
                    Some(value) => crate::env::set_var(key, value),
                    None => crate::env::remove_var(key),
                }
            }
        }
    }

    #[test]
    fn access_only_environment_login_does_not_refresh_or_persist_its_token() {
        let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let _restore = RestoreEnv(
            [
                "HOME",
                "JCODE_GLOBAL_HOME",
                "CLAUDE_CONFIG_DIR",
                "CLAUDE_CODE_OAUTH_TOKEN",
                "JCODE_TEST_SESSION",
            ]
            .into_iter()
            .map(|key| (key, jcode_env::var_os(key)))
            .collect(),
        );
        crate::env::set_var("HOME", sandbox.root());
        crate::env::set_var("JCODE_GLOBAL_HOME", sandbox.root().join("global"));
        crate::env::set_var("CLAUDE_CONFIG_DIR", sandbox.root().join("claude"));
        crate::env::set_var("JCODE_TEST_SESSION", "1");
        crate::env::set_var(
            "CLAUDE_CODE_OAUTH_TOKEN",
            "fixture-access-only-never-persist",
        );
        crate::auth::claude::trust_native_source().unwrap();
        let auth_path = crate::auth::claude::jcode_path().unwrap();
        assert!(!auth_path.exists());
        let selected = crate::auth::claude::load_credentials().unwrap();
        assert_eq!(selected.access_token, "fixture-access-only-never-persist");
        assert!(selected.refresh_token.is_empty());
        let mut report = AuthTestProviderReport::new(AuthTestTarget::Claude);
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(probe_claude_auth(&mut report));
        assert!(
            report.success,
            "{:?}",
            report
                .steps
                .iter()
                .map(|step| (&step.name, step.ok, &step.detail))
                .collect::<Vec<_>>()
        );
        assert_eq!(report.steps.len(), 2);
        assert!(report.steps.iter().all(|step| step.ok));
        assert_eq!(report.steps[0].name, "credential_probe");
        assert_eq!(report.steps[1].name, "refresh_probe");
        assert!(
            !auth_path.exists(),
            "environment credentials must remain unsaved"
        );
        assert_eq!(
            crate::auth::claude::load_credentials()
                .unwrap()
                .access_token,
            selected.access_token
        );
    }
}
