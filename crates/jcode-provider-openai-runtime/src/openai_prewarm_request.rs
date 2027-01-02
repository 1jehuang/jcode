use super::*;

impl OpenAIProvider {
    pub(super) async fn prewarm_request(&self, tools: &[ToolDefinition], system: &str) {
        if self.is_browser_only()
            || is_chatgpt_web_model(&self.model())
            || jcode_env::var("JCODE_OPENAI_PREWARM").is_ok_and(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "0" | "false" | "off"
                )
            })
        {
            return;
        }
        let mode = self
            .transport_mode
            .try_read()
            .map(|mode| *mode)
            .unwrap_or(OpenAITransportMode::HTTPS);
        if matches!(mode, OpenAITransportMode::HTTPS) {
            return;
        }
        // An existing response chain is more useful than a speculative prefix.
        // Never contend with active generation or keepalive for its socket.
        match self.persistent_ws.try_lock() {
            Ok(guard) if guard.is_none() => {}
            _ => return,
        }
        // Unlike foreground completion, preparation must not wait for model
        // discovery or OAuth refresh. A changed/fallback model simply makes
        // this speculative request incompatible at adoption time.
        let model = self.model();
        let model = model.strip_suffix("[1m]").unwrap_or(&model);
        let Ok(mut credentials) = self.credentials.try_write() else {
            return;
        };
        if super::openai_credentials::sync_locked(
            self.credential_mode_snapshot(),
            self.oauth_account_label().as_deref(),
            &mut credentials,
        )
        .is_err()
        {
            return;
        }
        let is_chatgpt_mode = Self::is_chatgpt_mode(&credentials);
        drop(credentials);
        self.reload_cached_reasoning_efforts();
        let request = self.response_request_for_model(model, &[], tools, system, is_chatgpt_mode);
        if matches!(mode.for_request(&request), OpenAITransportMode::HTTPS) {
            return;
        }
        if matches!(mode, OpenAITransportMode::Auto)
            && websocket_cooldown_remaining(
                &self.websocket_cooldowns,
                &openai_request_model(&request),
            )
            .await
            .is_some()
        {
            return;
        }
        self.prewarm.start(Arc::clone(&self.credentials), &request);
    }
}
