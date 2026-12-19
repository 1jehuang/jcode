use super::*;

impl OpenAIProvider {
    pub(super) fn scoped_context_window(&self) -> usize {
        let model = self.model();
        let (scope, base) = match self.credentials.try_read() {
            Ok(credentials) if Self::is_chatgpt_mode(&credentials) => {
                // Never borrow the globally active account for unmatched credentials.
                let scope = self.oauth_account_label().or_else(|| {
                    let accounts = jcode_base::auth::codex::list_accounts().ok()?;
                    jcode_base::auth::codex::account_label_for_credentials(&accounts, &credentials)
                });
                (scope, CHATGPT_API_BASE.to_string())
            }
            Ok(credentials) => (
                Some(Self::catalog_scope_for(&credentials)),
                Self::resolve_api_base(),
            ),
            // A credential switch owns this lock. Reading another account's
            // catalog here would be worse than temporarily using static limits.
            Err(_) => {
                return jcode_provider_core::context_limit_for_model_with_provider(
                    &model,
                    Some("openai"),
                )
                .unwrap_or(jcode_provider_core::DEFAULT_CONTEXT_LIMIT);
            }
        };
        jcode_base::provider::openai_context_limit_for_scope(&model, scope.as_deref(), &base)
            .unwrap_or(jcode_provider_core::DEFAULT_CONTEXT_LIMIT)
    }
}
