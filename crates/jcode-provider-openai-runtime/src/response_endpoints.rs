use super::{CHATGPT_API_BASE, CodexCredentials, OpenAIProvider, RESPONSES_PATH};

impl OpenAIProvider {
    pub(super) fn responses_url(credentials: &CodexCredentials) -> String {
        let base = if Self::is_chatgpt_mode(credentials) {
            // ChatGPT/Codex OAuth backend is fixed; a custom base only applies
            // to API-key usage of the native Responses API.
            CHATGPT_API_BASE.to_string()
        } else {
            Self::resolve_api_base()
        };
        format!("{}/{}", base.trim_end_matches('/'), RESPONSES_PATH)
    }

    /// Resolve the OpenAI Responses API base URL for **API-key** mode.
    ///
    /// Defaults to `https://api.openai.com/v1`, but honors a user override so
    /// the native `openai-api` provider can target a local/proxied Responses
    /// API endpoint (issue #343). Checked in order:
    /// `JCODE_OPENAI_API_BASE`, `OPENAI_BASE_URL`, `OPENAI_API_BASE`.
    ///
    /// The override must be an absolute `http(s)://` URL; anything else is
    /// logged and ignored so a malformed value never silently breaks requests.
    /// A `/responses` suffix is not expected here (it is appended by callers),
    /// so a trailing `/responses` is trimmed to avoid `.../responses/responses`.
    pub(crate) fn resolve_api_base() -> String {
        jcode_base::provider::openai::resolve_api_base()
    }

    pub(super) fn responses_ws_url(credentials: &CodexCredentials) -> String {
        let base = Self::responses_url(credentials);
        base.replace("https://", "wss://")
            .replace("http://", "ws://")
    }

    pub(super) fn responses_compact_url(credentials: &CodexCredentials) -> String {
        format!("{}/compact", Self::responses_url(credentials))
    }
}
