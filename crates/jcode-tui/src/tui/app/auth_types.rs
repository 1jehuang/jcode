#[derive(Debug, Clone)]
pub(crate) enum PendingLogin {
    /// Credentials are exchanging asynchronously. Keep input out of AI prompts/history.
    Exchanging { provider: String },
    /// SSH flow state and sensitive input are held separately, never in local auth.
    Remote,
    /// Choose Jcode's OAuth flow or Claude Code's CLI-managed sign-in.
    ClaudeMethodChoice,
    /// Waiting for user to paste Claude OAuth code for a specific stored account
    ClaudeAccount {
        verifier: String,
        label: String,
        expected_existing: bool,
        expected_identity: Option<String>,
        replace: bool,
        attempt: std::sync::Arc<std::sync::atomic::AtomicU8>,
        redirect_uri: Option<String>,
    },
    /// Waiting for user to paste an OpenAI OAuth callback URL/query for a specific stored account.
    OpenAiAccount {
        verifier: String,
        label: String,
        expected_existing: bool,
        expected_identity: Option<String>,
        replace: bool,
        attempt: std::sync::Arc<std::sync::atomic::AtomicU8>,
        expected_state: String,
        redirect_uri: String,
        device_fallback_cancelled: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    },
    /// Waiting for user to paste a Gemini OAuth callback URL/query or auth code.
    Gemini {
        verifier: String,
        expected_state: Option<String>,
        redirect_uri: String,
    },
    /// Waiting for user to paste an Antigravity OAuth callback URL/query.
    Antigravity {
        verifier: String,
        expected_state: String,
        redirect_uri: String,
    },
    /// Official `agy acp --login` is running and waiting for the pasted code.
    AntigravityCli {
        input: std::sync::mpsc::Sender<String>,
    },
    /// Waiting for user to paste any API key (provider auto-detected from prefix).
    AutoApiKey,
    /// Waiting for user to disambiguate or name the provider for an already-pasted API key.
    ApiKeyChooseProvider {
        key: String,
        candidates: &'static [&'static str],
    },
    /// Waiting for user to paste an API key for an OpenAI-compatible provider.
    ApiKeyProfile {
        provider_id: String,
        provider: String,
        auth_method: String,
        docs_url: String,
        env_file: String,
        key_name: String,
        default_model: Option<String>,
        endpoint: Option<String>,
        api_key_optional: bool,
        openai_compatible_profile: Option<crate::provider_catalog::OpenAiCompatibleProfile>,
    },
    /// Waiting for the user to paste a custom OpenAI-compatible API base.
    OpenAiCompatibleApiBase {
        profile: crate::provider_catalog::OpenAiCompatibleProfile,
    },
    /// Waiting for user to paste a Cursor API key.
    CursorApiKey,
    /// GitHub Copilot device flow in progress (polling in background)
    Copilot,
    /// Native Muse subscription device flow in progress (polling in background).
    ///
    /// The background task never persists credentials itself. It places
    /// approved credentials into `approved` only while `cancelled` is unset,
    /// then publishes a completion event. The main-thread
    /// `handle_login_completed` takes the credentials from the slot and saves
    /// them synchronously, so `/cancel` (which sets `cancelled` and drops the
    /// slot) can never be followed by a credential write. `attempt` is an
    /// opaque per-attempt id that scopes progress/completion events to the
    /// exact pending attempt across sessions sharing the global bus.
    MuseSubscription {
        attempt: String,
        cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
        approved: std::sync::Arc<std::sync::Mutex<Option<crate::auth::muse::MuseCredentials>>>,
    },
    /// Grok Build device/browser flow in progress via Jcode's managed backend.
    GrokBuild,
    /// Waiting for the user to choose which external auth sources to import.
    AutoImportSelection {
        candidates: Vec<crate::external_auth::ExternalAuthReviewCandidate>,
    },
    /// Waiting for Azure OpenAI endpoint.
    AzureEndpoint,
    /// Waiting for Azure OpenAI deployment/model name.
    AzureModel { endpoint: String },
    /// Waiting for Azure OpenAI auth method choice.
    AzureAuthChoice { endpoint: String, model: String },
    /// Waiting for Azure OpenAI API key.
    AzureApiKey { endpoint: String, model: String },
}

impl PendingLogin {
    pub(crate) fn cancel_saved_attempt(&self) -> bool {
        use std::sync::atomic::Ordering;
        match self {
            Self::ClaudeAccount { attempt, .. } | Self::OpenAiAccount { attempt, .. } => loop {
                let state = attempt.load(Ordering::Acquire);
                match state {
                    0 | 4 => {
                        if attempt
                            .compare_exchange(state, 2, Ordering::AcqRel, Ordering::Acquire)
                            .is_ok()
                        {
                            break true;
                        }
                    }
                    1 => break false,
                    _ => break true,
                }
            },
            _ => true,
        }
    }

    pub(crate) fn is_exchanging(&self) -> bool {
        match self {
            Self::ClaudeAccount { attempt, .. } | Self::OpenAiAccount { attempt, .. } => {
                matches!(attempt.load(std::sync::atomic::Ordering::Acquire), 1 | 4)
            }
            _ => false,
        }
    }

    pub(crate) fn telemetry_context(&self) -> Option<(String, String)> {
        match self {
            Self::Exchanging { provider } => Some((provider.clone(), "oauth".to_string())),
            Self::Remote => None,
            Self::ClaudeMethodChoice => None,
            Self::ClaudeAccount { .. } => Some(("claude".to_string(), "oauth".to_string())),
            Self::OpenAiAccount { .. } => Some(("openai".to_string(), "oauth".to_string())),
            Self::Gemini { .. } => Some(("gemini".to_string(), "oauth".to_string())),
            Self::Antigravity { .. } | Self::AntigravityCli { .. } => {
                Some(("antigravity".to_string(), "oauth".to_string()))
            }
            Self::AutoApiKey | Self::ApiKeyChooseProvider { .. } => {
                Some(("api-key".to_string(), "api_key".to_string()))
            }
            Self::ApiKeyProfile {
                provider_id,
                auth_method,
                ..
            } => Some((provider_id.clone(), auth_method.clone())),
            Self::OpenAiCompatibleApiBase { profile } => {
                let resolved = crate::provider_catalog::resolve_openai_compatible_profile(*profile);
                Some((
                    resolved.id,
                    if resolved.requires_api_key {
                        "api_key".to_string()
                    } else {
                        "local_endpoint".to_string()
                    },
                ))
            }
            Self::CursorApiKey => Some(("cursor".to_string(), "api_key".to_string())),
            Self::Copilot => Some(("copilot".to_string(), "device_code".to_string())),
            Self::MuseSubscription { .. } => {
                Some(("muse-subscription".to_string(), "device_code".to_string()))
            }
            Self::GrokBuild => Some(("grok-build".to_string(), "oauth".to_string())),
            Self::AutoImportSelection { .. } => None,
            Self::AzureEndpoint | Self::AzureModel { .. } | Self::AzureAuthChoice { .. } => {
                Some(("azure".to_string(), "hybrid".to_string()))
            }
            Self::AzureApiKey { .. } => Some(("azure".to_string(), "api_key".to_string())),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum PendingAccountInput {
    Rename {
        provider_id: String,
        label: String,
    },
    NewAccountLabel {
        provider_id: String,
        display_name: String,
    },
    CommandValue {
        prompt: String,
        command_prefix: String,
        empty_value: Option<String>,
        status_notice: String,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum AccountCommand {
    ChooseAddProvider,
    OpenOverlay {
        provider_filter: Option<String>,
    },
    Doctor {
        provider_id: Option<String>,
    },
    ShowSettings {
        provider_id: String,
    },
    Login {
        provider_id: String,
    },
    JcodeStatus,
    JcodeManage,
    JcodeLogout,
    Add {
        provider_id: String,
        label: Option<String>,
    },
    Replace {
        provider_id: String,
        label: String,
    },
    Reauthenticate {
        provider_id: String,
        label: String,
    },
    Rename {
        provider_id: String,
        label: String,
        new_label: Option<String>,
    },
    /// Pin THIS window to a stored account (`/accounts switch <label>`).
    UseInWindow {
        provider_id: String,
        label: String,
    },
    /// Change the default account for new and unpinned windows.
    SetDefault {
        provider_id: String,
        label: String,
    },
    /// Unpin this window (`None` = every provider) so it follows the default.
    Unpin {
        provider_id: Option<String>,
    },
    /// Per-window same-provider account failover.
    Failover(AccountFailoverMode),
    Remove {
        provider_id: String,
        label: String,
    },
    SetDefaultProvider(Option<String>),
    SetDefaultModel(Option<String>),
    SetOpenAiTransport(Option<String>),
    SetOpenAiEffort(Option<String>),
    SetOpenAiFast(bool),
    /// Run a saved Claude account through the Claude Code CLI, or not.
    SetClaudeCodeCli {
        label: String,
        enabled: bool,
    },
    SetCopilotPremium(Option<String>),
    SetOpenAiCompatApiBase(Option<String>),
    SetOpenAiCompatApiKeyName(Option<String>),
    SetOpenAiCompatEnvFile(Option<String>),
    SetOpenAiCompatDefaultModel(Option<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AccountFailoverMode {
    On,
    Off,
    /// Clear the per-window override and use the config default.
    Default,
    Status,
}
