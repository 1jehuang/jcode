use super::OpenAiCompatibleProfile;

// Anthropic and OpenAI also expose OpenAI-compatible `/v1/chat/completions` endpoints for
// `provider-doctor` / `provider-test-coverage`. These ids alias `anthropic-api` / `openai-api`:
// auth activation uses the native runtime while live HTTP probes hit these hosts (Anthropic uses
// `x-api-key` + `anthropic-version` in the probe layer). `default_model` is None for live catalog.
pub const ANTHROPIC_OPENAI_COMPAT_PROFILE: OpenAiCompatibleProfile = OpenAiCompatibleProfile {
    id: "anthropic-api",
    display_name: "Anthropic API",
    api_base: "https://api.anthropic.com/v1",
    api_key_env: "ANTHROPIC_API_KEY",
    env_file: "anthropic.env",
    setup_url: "https://docs.anthropic.com/en/api/openai-sdk",
    default_model: None,
    requires_api_key: true,
};

pub const OPENAI_NATIVE_OPENAI_COMPAT_PROFILE: OpenAiCompatibleProfile = OpenAiCompatibleProfile {
    id: "openai-api",
    display_name: "OpenAI API",
    api_base: "https://api.openai.com/v1",
    api_key_env: "OPENAI_API_KEY",
    env_file: "openai.env",
    setup_url: "https://platform.openai.com/api-keys",
    default_model: None,
    requires_api_key: true,
};

pub const GEMINI_OPENAI_COMPAT_PROFILE: OpenAiCompatibleProfile = OpenAiCompatibleProfile {
    id: "gemini-api",
    display_name: "Gemini API",
    // Google's official OpenAI-compatible surface for the Gemini Developer API.
    // The `/models` endpoint here returns `models/`-prefixed ids, which the live
    // probe layer normalizes back to bare model names.
    api_base: "https://generativelanguage.googleapis.com/v1beta/openai",
    api_key_env: "GEMINI_API_KEY",
    env_file: "gemini.env",
    setup_url: "https://ai.google.dev/gemini-api/docs/openai",
    default_model: Some("gemini-2.5-flash"),
    requires_api_key: true,
};
