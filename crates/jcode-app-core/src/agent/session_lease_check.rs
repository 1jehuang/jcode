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
        }
        let identity_verified = if self.provider.name() == "serverless-byok" {
            false
        } else {
            crate::provider::account_routes::retain_session_account_pins(
                self.provider.as_ref(),
                &self.session,
                None,
            );
            crate::provider::account_routes::ensure_account_identity(
                self.provider.as_ref(),
                &self.session,
            )?
        };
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
