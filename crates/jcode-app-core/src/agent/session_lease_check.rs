use super::*;

impl Agent {
    /// Refuse to run a model turn when this session moved to another machine
    /// or this in-memory copy is older than the transcript on disk.
    pub(crate) fn ensure_session_lease(&self) -> Result<()> {
        if self.provider.name() == "serverless" {
            let gateway_model = self.provider_model();
            let model_supported = self
                .session
                .model
                .as_deref()
                .is_none_or(|model| model == gateway_model);
            anyhow::ensure!(
                model_supported,
                "Serverless gateway could not restore this session's saved model. The saved model and account pins were kept unchanged. Select the model again with /model before retrying. No inference request was sent."
            );
            // A private endpoint can serve the same model ID as a vault
            // account. A failed worker restore must not bill that account.
            if let Some(saved) = self.session.route_api_method.as_deref() {
                use jcode_provider_core::ModelRouteApiMethod as Method;
                let expected = Method::parse(saved);
                if !expected.is_openai_credential_route()
                    && !expected.is_anthropic_credential_route()
                    && !matches!(expected, Method::Current | Method::RemoteCatalog)
                {
                    anyhow::ensure!(
                        self.provider
                            .active_route_api_method()
                            .as_deref()
                            .map(Method::parse)
                            .as_ref()
                            == Some(&expected),
                        "The saved desktop provider is unavailable. Choose a route with /model or reconnect with /login. No inference request was sent."
                    );
                }
            }
        }
        crate::provider::account_routes::retain_session_account_pins(
            self.provider.as_ref(),
            &self.session,
            None,
        );
        let identity_verified = crate::provider::account_routes::ensure_account_identity(
            self.provider.as_ref(),
            &self.session,
        )?;
        let account_route = self
            .session
            .route_api_method
            .as_deref()
            .or(self.session.provider_key.as_deref());
        // Serverless BYOK turns resolve the tenant's own credential through the
        // auth proxy, so a locally pinned saved account cannot (and need not)
        // be restored on the runtime host.
        let expected = account_route.and_then(jcode_provider_core::oauth_account_label);
        let observed = self.provider.oauth_account_label();
        if let Some(expected) = expected
            && crate::session_policy::saved_account_mismatch(
                Some(expected),
                observed.as_deref(),
                self.provider.name() == "serverless-byok",
            )
            && !identity_verified
        {
            anyhow::bail!(
                "Saved account '{}' could not be restored for this session. Select an available account using /model or /login before sending a request.",
                expected
            );
        }
        // If the requested model was rejected, even the correct account
        // might be on a different model or billing method.
        anyhow::ensure!(
            !self.unresolved_relay_route(),
            "Could not restore this serverless session's saved route locally. Select a local model with /model before sending a request."
        );
        match self.session.migration_lease_block() {
            Some(block) => Err(anyhow::anyhow!("Session is not runnable here: {block}")),
            None => Ok(()),
        }
    }

    /// True when this copy may not run turns on this machine.
    pub(crate) fn session_lease_blocked(&self) -> bool {
        self.session.migration_lease_block().is_some()
    }

    /// True when a newer migrated transcript replaced this copy on disk.
    pub(crate) fn session_copy_is_stale(&self) -> bool {
        matches!(
            self.session.migration_lease_block(),
            Some(crate::storage::SessionLeaseBlock::StaleCopy { .. })
        )
    }
}
