use super::*;

pub(super) async fn init_provider_with_model_policy(
    choice: &ProviderChoice,
    model: Option<&str>,
    show_init_messages: bool,
    allow_login_bootstrap: bool,
    allow_deferred_auth: bool,
    strict_model: bool,
    requested: &std::collections::BTreeMap<String, crate::provider::AccountPin>,
) -> Result<Arc<dyn provider::Provider>> {
    // Provider construction resolves concrete runtimes through the base
    // crate's external-runtime registry (composition-root pattern). The
    // binary's normal path registers them in `startup::run()`, but this
    // function is also entered directly by validation/login/test flows that
    // never run startup. Registration is idempotent, so do it here too;
    // otherwise Auto-init silently loses registry-backed runtimes (e.g. the
    // OpenRouter/OpenAI-compatible factory) and their model-picker routes.
    crate::cli::startup::register_external_provider_runtimes();

    let mut pins = auth::account_selectors::normalize(requested)?;
    let captured_model = model
        .or_else(|| env_model_for_choice(choice))
        .map(|model| auth::account_selectors::capture_model(model, &mut pins))
        .transpose()?;
    let model = captured_model.as_deref();
    let multi = |prefer_openai| -> Result<provider::MultiProvider> {
        if pins.is_empty() {
            Ok(provider::MultiProvider::with_preference_fast(prefer_openai))
        } else {
            provider::MultiProvider::with_startup_account_pins(prefer_openai, &pins)
        }
    };

    if let Ok(profile_name) = jcode_env::var("JCODE_PROVIDER_PROFILE_NAME")
        && !profile_name.trim().is_empty()
    {
        crate::provider_catalog::apply_named_provider_profile_env(profile_name.trim())?;
        crate::env::set_var("JCODE_PROVIDER_PROFILE_ACTIVE", "1");
    }

    if jcode_env::var_os("JCODE_PROVIDER_PROFILE_ACTIVE").is_none()
        && jcode_env::var_os("JCODE_NAMED_PROVIDER_PROFILE").is_none()
    {
        if let Some(profile) = profile_for_choice(choice) {
            apply_openai_compatible_profile_env(Some(profile));
        } else {
            apply_openai_compatible_profile_env(None);
        }
    }

    let init_notice = |message: &str| {
        if show_init_messages {
            output::stderr_info(message);
        }
    };

    let provider: Arc<dyn provider::Provider> = match choice {
        ProviderChoice::Jcode => {
            init_notice("Using Jcode subscription provider");
            Arc::new(provider::jcode::JcodeProvider::new())
        }
        ProviderChoice::Claude => {
            disable_subscription_runtime_mode();
            if !pins.contains_key("claude") {
                ensure_claude_auth_allowed_for_explicit_choice()?;
            }
            init_notice("Using Claude as the initial provider (use /model to switch)");
            select_initial_model_provider("claude");
            Arc::new(multi(false)?)
        }
        ProviderChoice::AnthropicApi => {
            disable_subscription_runtime_mode();
            ensure_external_api_key_auth_allowed_for_explicit_choice("ANTHROPIC_API_KEY")?;
            init_notice("Using Anthropic API key as the initial provider (use /model to switch)");
            select_initial_model_provider("claude");
            Arc::new(multi(false)?)
        }
        ProviderChoice::Openai => {
            disable_subscription_runtime_mode();
            if !pins.contains_key("openai") {
                ensure_openai_auth_allowed_for_explicit_choice()?;
            }
            init_notice("Using OpenAI as the initial provider (use /model to switch)");
            select_initial_model_provider("openai");
            Arc::new(multi(true)?)
        }
        ProviderChoice::OpenaiApi => {
            disable_subscription_runtime_mode();
            ensure_external_api_key_auth_allowed_for_explicit_choice("OPENAI_API_KEY")?;
            init_notice("Using OpenAI API key as the initial provider (use /model to switch)");
            select_initial_model_provider("openai");
            Arc::new(multi(true)?)
        }
        ProviderChoice::Cursor => {
            disable_subscription_runtime_mode();
            ensure_cursor_auth_allowed_for_explicit_choice()?;
            init_notice("Using Cursor native HTTPS provider (experimental)");
            clear_initial_model_provider();
            crate::env::set_var("JCODE_ACTIVE_PROVIDER", "cursor");
            Arc::new(jcode_provider_cursor_runtime::CursorCliProvider::new())
        }
        ProviderChoice::Copilot => {
            disable_subscription_runtime_mode();
            ensure_copilot_auth_allowed_for_explicit_choice()?;
            init_notice("Using GitHub Copilot API as the initial provider (use /model to switch)");
            select_initial_model_provider("copilot");
            Arc::new(multi(false)?)
        }
        ProviderChoice::Gemini => {
            disable_subscription_runtime_mode();
            ensure_gemini_auth_allowed_for_explicit_choice()?;
            if auth::gemini::has_api_key() {
                init_notice(
                    "Using Gemini provider (official Gemini Developer API key, generativelanguage.googleapis.com)",
                );
            } else {
                init_notice("Using Gemini provider (native Google Code Assist OAuth)");
            }
            clear_initial_model_provider();
            crate::env::set_var("JCODE_ACTIVE_PROVIDER", "gemini");
            Arc::new(jcode_provider_gemini_runtime::GeminiProvider::new())
        }
        ProviderChoice::GrokBuild => {
            disable_subscription_runtime_mode();
            init_notice("Using Grok Build subscription (Grok CLI login, direct HTTPS)");
            clear_initial_model_provider();
            crate::env::set_var("JCODE_ACTIVE_PROVIDER", "grok-build");
            crate::provider::external::instantiate_external_provider(
                crate::provider::external::GROK_BUILD_RUNTIME,
            )
            .ok_or_else(|| anyhow::anyhow!("Grok Build runtime is not registered"))?
        }
        ProviderChoice::Openrouter => {
            disable_subscription_runtime_mode();
            ensure_external_api_key_auth_allowed_for_explicit_choice("OPENROUTER_API_KEY")?;
            init_notice("Using OpenRouter as the initial provider (use /model to switch)");
            select_initial_model_provider("openrouter");
            Arc::new(multi(false)?)
        }
        ProviderChoice::Bedrock => {
            disable_subscription_runtime_mode();
            init_notice("Using AWS Bedrock as the initial provider (use /model to switch)");
            select_initial_model_provider("bedrock");
            Arc::new(multi(false)?)
        }
        ProviderChoice::Azure => {
            disable_subscription_runtime_mode();
            let model = crate::provider::activation::apply_azure_openai_runtime()?;
            init_notice("Using Azure OpenAI as the initial provider (use /model to switch)");
            let multi = multi(false)?;
            if let Some(model) = model
                && let Err(error) = multi.set_model(&model)
            {
                crate::logging::warn(&format!(
                    "Could not select the default Azure model: {error}"
                ));
            }
            Arc::new(multi)
        }
        ProviderChoice::Opencode
        | ProviderChoice::OpencodeGo
        | ProviderChoice::Zai
        | ProviderChoice::Ai302
        | ProviderChoice::Baseten
        | ProviderChoice::Conifer
        | ProviderChoice::Cortecs
        | ProviderChoice::Comtegra
        | ProviderChoice::Deepseek
        | ProviderChoice::Fpt
        | ProviderChoice::Firmware
        | ProviderChoice::HuggingFace
        | ProviderChoice::MoonshotAi
        | ProviderChoice::Kimi
        | ProviderChoice::Nebius
        | ProviderChoice::Scaleway
        | ProviderChoice::Stackit
        | ProviderChoice::Groq
        | ProviderChoice::Mistral
        | ProviderChoice::Perplexity
        | ProviderChoice::TogetherAi
        | ProviderChoice::Deepinfra
        | ProviderChoice::Fireworks
        | ProviderChoice::Novita
        | ProviderChoice::Minimax
        | ProviderChoice::Xai
        | ProviderChoice::NvidiaNim
        | ProviderChoice::XiaomiMimo
        | ProviderChoice::MetaMuse
        | ProviderChoice::Celeris
        | ProviderChoice::Venice
        | ProviderChoice::YoloAuto
        | ProviderChoice::Lmstudio
        | ProviderChoice::Ollama
        | ProviderChoice::Chutes
        | ProviderChoice::Cerebras
        | ProviderChoice::Belvedir
        | ProviderChoice::Orcarouter
        | ProviderChoice::AlibabaCodingPlan
        | ProviderChoice::GeminiApi
        | ProviderChoice::MuseSubscription
        | ProviderChoice::OpenaiCompatible => {
            crate::cli::compatible_runtime::init_compatible_runtime(choice, &init_notice).await?
        }
        ProviderChoice::Antigravity => {
            disable_subscription_runtime_mode();
            ensure_antigravity_auth_allowed_for_explicit_choice()?;
            init_notice("Using Antigravity provider (experimental)");
            clear_initial_model_provider();
            crate::env::set_var("JCODE_ACTIVE_PROVIDER", "antigravity");
            Arc::new(jcode_provider_antigravity_runtime::AntigravityProvider::new())
        }
        ProviderChoice::Google => {
            disable_subscription_runtime_mode();
            init_notice(
                "Note: Google/Gmail is not a model provider. Using auto-detect for model provider.",
            );
            init_notice(
                "Gmail credentials can be configured with `jcode login google`; the gmail tool is enabled by default in the full tool profile.",
            );
            clear_initial_model_provider();
            Arc::new(multi(false)?)
        }
        ProviderChoice::Auto if !pins.is_empty() => {
            disable_subscription_runtime_mode_preserving_active_provider_profile();
            clear_initial_model_provider();
            let provider = multi(false)?;
            crate::env::set_var("JCODE_ACTIVE_PROVIDER", provider.name().to_lowercase());
            Arc::new(provider)
        }
        ProviderChoice::Auto => {
            disable_subscription_runtime_mode_preserving_active_provider_profile();
            clear_initial_model_provider();
            let auto_detect_start = std::time::Instant::now();
            let mut availability = detect_auto_provider_flags().await;

            let reviewed_external_auth = if !availability.has_any_provider() {
                maybe_run_external_auth_auto_import_flow().await?.is_some()
            } else {
                false
            };

            if reviewed_external_auth {
                availability = detect_auto_provider_flags().await;
            }

            let auto_detect_ms = auto_detect_start.elapsed().as_millis();

            if !availability.has_any_provider() {
                let supplemental_start = std::time::Instant::now();
                let mut has_claude = availability.has_claude;
                let mut has_openai = availability.has_openai;
                let mut has_copilot = availability.has_copilot;
                let has_antigravity = availability.has_antigravity;
                let mut has_gemini = availability.has_gemini;
                let mut has_cursor = availability.has_cursor;
                let mut has_openrouter = availability.has_openrouter;
                let mut has_other_provider = has_claude
                    || has_copilot
                    || has_antigravity
                    || has_gemini
                    || has_cursor
                    || has_openrouter;

                if !has_openai {
                    has_openai = maybe_enable_legacy_codex_auth_for_auto(has_other_provider)?;
                }
                has_other_provider = has_openai
                    || has_claude
                    || has_copilot
                    || has_antigravity
                    || has_gemini
                    || has_cursor
                    || has_openrouter;

                if !has_claude {
                    has_claude =
                        maybe_enable_claude_auth_for_auto(has_other_provider && !has_claude)?;
                }
                has_other_provider = has_openai
                    || has_claude
                    || has_copilot
                    || has_antigravity
                    || has_gemini
                    || has_cursor
                    || has_openrouter;

                if !has_copilot {
                    has_copilot =
                        maybe_enable_copilot_auth_for_auto(has_other_provider && !has_copilot)?;
                }
                has_other_provider = has_openai
                    || has_claude
                    || has_copilot
                    || has_antigravity
                    || has_gemini
                    || has_cursor
                    || has_openrouter;

                if !has_gemini {
                    has_gemini =
                        maybe_enable_gemini_auth_for_auto(has_other_provider && !has_gemini)?;
                }
                has_other_provider = has_openai
                    || has_claude
                    || has_copilot
                    || has_antigravity
                    || has_gemini
                    || has_cursor
                    || has_openrouter;

                if !has_cursor {
                    has_cursor =
                        maybe_enable_cursor_auth_for_auto(has_other_provider && !has_cursor)?;
                }

                if !has_openrouter {
                    has_openrouter = maybe_enable_compat_provider_for_auto()?;
                }

                has_other_provider = has_openai
                    || has_claude
                    || has_copilot
                    || has_antigravity
                    || has_gemini
                    || has_cursor
                    || has_openrouter;

                if !has_openrouter {
                    has_openrouter = maybe_enable_external_api_key_auth_for_auto(
                        has_other_provider && !has_openrouter,
                    )?;
                }

                availability = AutoProviderAvailability {
                    auth_status: auth::AuthStatus::check_fast(),
                    has_claude,
                    has_openai,
                    has_copilot,
                    has_antigravity,
                    has_gemini,
                    has_cursor,
                    has_openrouter,
                };
                crate::logging::info(&format!(
                    "[TIMING] auto_provider_bootstrap: detect={}ms, external_import={}, supplemental={}ms, final_has_any={}",
                    auto_detect_ms,
                    reviewed_external_auth,
                    supplemental_start.elapsed().as_millis(),
                    availability.has_any_provider()
                ));
            } else {
                crate::logging::info(&format!(
                    "[TIMING] auto_provider_bootstrap: detect={}ms, external_import={}, supplemental=skipped, final_has_any=true",
                    auto_detect_ms, reviewed_external_auth
                ));
            }

            if availability.has_any_provider() {
                let multi = provider::MultiProvider::from_auth_status(availability.auth_status);
                init_notice(&format!(
                    "Using {} (use /model to switch models)",
                    multi.name()
                ));
                crate::env::set_var("JCODE_ACTIVE_PROVIDER", multi.name().to_lowercase());
                Arc::new(multi)
            } else {
                let non_interactive = jcode_env::var("JCODE_NON_INTERACTIVE").is_ok();
                // Both Desktop and TUI clients authenticate through the running
                // daemon. Keep request-time auth checks, but let the control plane
                // start with an empty provider. Other CLI entry points retain their
                // guard unless the interactive TUI explicitly opts in.
                if allow_deferred_auth
                    || jcode_env::var_os("JCODE_DEFERRED_AUTH_BOOTSTRAP").is_some()
                {
                    crate::logging::info(
                        "No credentials configured; booting deferred-auth MultiProvider for client onboarding",
                    );
                    let multi = provider::MultiProvider::from_auth_status(availability.auth_status);
                    crate::env::set_var("JCODE_ACTIVE_PROVIDER", multi.name().to_lowercase());
                    Arc::new(multi)
                } else if non_interactive {
                    anyhow::bail!(
                        "No credentials configured. Run 'jcode login' or set ANTHROPIC_API_KEY to authenticate."
                    );
                } else if !allow_login_bootstrap {
                    anyhow::bail!(
                        "No credentials configured for provider auto-detection; automatic login/bootstrap is disabled during validation."
                    );
                } else {
                    let provider_desc = prompt_login_provider_selection(
                        &crate::provider_catalog::auto_init_login_providers(),
                        "No credentials found. Let's log in!\n\nChoose a provider:",
                    )?;
                    Box::pin(login_and_bootstrap_provider(provider_desc, None)).await?
                }
            }
        }
    };

    if let Some(mode) = explicit_credential_mode(choice) {
        provider.set_credential_mode(mode).map_err(|err| {
            anyhow::anyhow!(
                "Failed to select the credential route for --provider {}: {err}",
                choice.as_arg_value()
            )
        })?;
    }

    if jcode_env::var_os("JCODE_PROVIDER_PROFILE_ACTIVE").is_none()
        && jcode_env::var_os("JCODE_NAMED_PROVIDER_PROFILE").is_none()
        && model.is_none()
        && let Some(profile) = profile_for_choice(choice)
        && let Some(default_model) = resolved_profile_default_model(profile)
        && provider.set_model(&default_model).is_ok()
    {
        let resolved = resolve_openai_compatible_profile(profile);
        init_notice(&format!(
            "Using default model for {}: {}",
            resolved.display_name, default_model
        ));
    }

    if let Some(model_name) = model {
        let selected = match provider::account_routes::startup_model_route(
            provider.as_ref(),
            model_name,
            &pins,
        )? {
            Some((route, pin)) => provider.set_account_route(&route, &pin),
            None => provider.set_model(model_name),
        };
        if let Err(e) = selected {
            if strict_model {
                anyhow::bail!("Failed to select model '{model_name}': {e}");
            }
            init_notice(&format!(
                "Warning: failed to set model '{}': {}",
                model_name, e
            ));
        } else {
            init_notice(&format!("Using model: {}", model_name));
        }
    }

    if let Some(kind) = crate::provider::AccountProviderKind::from_key(provider.name())
        && let Some(pin) = pins.get(kind.key())
    {
        provider.set_account_pin(kind, Some(pin.clone()))?;
    }
    Ok(provider)
}
